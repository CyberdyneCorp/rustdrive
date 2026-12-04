//! Readiness probes. Each adapter exposes one; `/readyz` reports their results.

use async_trait::async_trait;

/// Why a dependency is not ready. The message is for logs only and is never sent to clients.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ProbeError(pub String);

/// A dependency that `/readyz` checks.
#[async_trait]
pub trait HealthProbe: Send + Sync + std::fmt::Debug {
    /// Stable dependency name reported to clients, e.g. `database` or `blob_store`.
    fn name(&self) -> &'static str;

    /// Succeeds when the dependency is reachable and usable.
    async fn check(&self) -> Result<(), ProbeError>;
}
