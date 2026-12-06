//! The `EgressClient` webhooks and hooks send through (phase 5, decision C5): the
//! `rustdrive-egress` guard built from `egress.*`, over the system resolver and the platform's
//! trusted roots. The development overrides are warned about at startup.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rustdrive_application::ports::{EgressClient, EgressError, EgressRequest, EgressResponse};
use rustdrive_domain::EgressAllowlist;
use rustdrive_egress::{EgressGuard, EgressSettings};

use crate::config::{Config, EgressConfig};

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "W2-DISPATCH and W2-HOOK-PIPELINE wire it into their jobs"
    )
)]
pub fn egress_client(config: &Config) -> Arc<dyn EgressClient> {
    if config.egress.is_relaxed() {
        warn_relaxed();
    }
    match EgressGuard::new(settings(&config.egress)) {
        Ok(guard) => Arc::new(guard),
        // Unreachable with these settings (no custom roots); fail closed all the same.
        Err(err) => refused(&err),
    }
}

fn warn_relaxed() {
    tracing::warn!("egress.allow_private_targets or egress.allow_http is set: development only");
}

fn refused(err: &rustdrive_egress::SetupError) -> Arc<dyn EgressClient> {
    tracing::error!(error = %err, "egress guard not built: outbound requests refused");
    Arc::new(Refused)
}

fn settings(config: &EgressConfig) -> EgressSettings {
    EgressSettings {
        timeout: Duration::from_secs(config.timeout_seconds),
        max_response_bytes: config.max_response_bytes,
        allow_private_targets: config.allow_private_targets,
        allow_http: config.allow_http,
        trust_only_pem: None,
    }
}

/// Sends nothing: the client used if the guard cannot be built.
#[derive(Debug)]
struct Refused;

#[async_trait]
impl EgressClient for Refused {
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
    use rustdrive_domain::BlockClass;

    use super::*;

    #[test]
    fn the_settings_follow_the_configuration() {
        let config = EgressConfig {
            timeout_seconds: 3,
            max_response_bytes: 4096,
            allow_private_targets: true,
            allow_http: false,
        };
        let s = settings(&config);
        assert_eq!(s.timeout, Duration::from_secs(3));
        assert_eq!(s.max_response_bytes, 4096);
        assert!(s.allow_private_targets && !s.allow_http);
        assert!(
            s.trust_only_pem.is_none(),
            "production trusts the platform roots"
        );
    }

    #[tokio::test]
    async fn the_default_guard_refuses_private_and_plain_http_targets() {
        let client = egress_client(&Config::default());
        let any = EgressAllowlist::any();
        let metadata = client.check_target("https://169.254.169.254/", &any).await;
        assert_eq!(
            metadata,
            Err(EgressError::Blocked(BlockClass::PrivateAddress))
        );
        let http = client.check_target("http://example.com/", &any).await;
        assert_eq!(http, Err(EgressError::Blocked(BlockClass::Scheme)));
        let loopback = client.check_target("https://localhost/", &any).await;
        assert_eq!(
            loopback,
            Err(EgressError::Blocked(BlockClass::PrivateAddress))
        );
    }

    #[tokio::test]
    async fn the_refusing_fallback_sends_nothing() {
        let any = EgressAllowlist::any();
        let refused = Refused.check_target("https://example.com/", &any).await;
        assert_eq!(refused, Err(EgressError::Network));
    }
}
