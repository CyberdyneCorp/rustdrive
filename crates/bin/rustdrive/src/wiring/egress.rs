//! The `EgressClient` webhooks and hooks send through (phase 5, decision C5).
//!
//! Placeholder (W1-CORE): every request fails as unreachable, so nothing leaves the process.
//! W2-EGRESS replaces [`egress_client`] with the `rustdrive-egress` guard built from
//! `egress.*`.

use std::sync::Arc;

use async_trait::async_trait;
use rustdrive_application::ports::{EgressClient, EgressError, EgressRequest, EgressResponse};
use rustdrive_domain::EgressAllowlist;

use crate::config::Config;
// Linked now so W2-EGRESS fills its crate without editing the binary's manifest.
use rustdrive_egress as _;

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "W2-EGRESS and W2-DISPATCH wire it into their jobs"
    )
)]
pub fn egress_client(config: &Config) -> Arc<dyn EgressClient> {
    if config.egress.is_relaxed() {
        tracing::warn!(
            "egress.allow_private_targets or egress.allow_http is set: development only"
        );
    }
    Arc::new(Unwired)
}

/// Sends nothing until the egress guard is wired.
#[derive(Debug)]
struct Unwired;

#[async_trait]
impl EgressClient for Unwired {
    async fn send(&self, _request: EgressRequest) -> Result<EgressResponse, EgressError> {
        Err(EgressError::Network)
    }

    async fn check_target(
        &self,
        _url: &str,
        _allowlist: &EgressAllowlist,
    ) -> Result<(), EgressError> {
        Err(EgressError::Network)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nothing_leaves_the_process_until_the_guard_is_wired() {
        let client = egress_client(&Config::default());
        let any = EgressAllowlist::any();
        let refused = client.check_target("https://example.com/", &any).await;
        assert_eq!(refused, Err(EgressError::Network));
    }
}
