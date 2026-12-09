//! What the HTTP layer needs from the running process.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustdrive_application::auth::RequestAuthenticator;
use rustdrive_application::tenancy::{TenantRouter, TenantServices};
use rustdrive_application::{AppError, HealthProbe, RequestContext};
use rustdrive_domain::shard::RoutingKeyKind;
use sha2::{Digest, Sha256};

/// Health and readiness.
#[derive(Debug, Clone)]
pub struct ApiState {
    /// Dependencies `/readyz` checks.
    pub probes: Vec<Arc<dyn HealthProbe>>,
    /// Set when shutdown starts; `/readyz` then answers 503.
    pub draining: Arc<AtomicBool>,
    /// Upper bound for one probe.
    pub probe_timeout: Duration,
}

/// State of the `/v1` routes.
///
/// It holds no `Services` (phase 8, decision T4): a route reaches the use cases only through
/// the router, with the services of its caller's shard ([`crate::auth::RequireScope`] hands them
/// over after authentication), so a path that skips routing does not compile.
#[derive(Debug, Clone)]
pub struct AppState {
    /// Turns a request's bearer token and tenant header into a `RequestContext`.
    pub auth: Arc<dyn RequestAuthenticator>,
    /// Hands each tenant the services of its shard.
    pub router: Arc<TenantRouter>,
}

impl AppState {
    /// The services of the shard holding `ctx`'s tenant, bound to it.
    pub async fn services_for(&self, ctx: &RequestContext) -> Result<TenantServices, AppError> {
        self.router.services(ctx.tenant).await
    }

    /// The services that answer a public token (a share link or a file request), found by the
    /// token's SHA-256, the hash its shard stores (T7). A token the catalog does not know is the
    /// 404 of an unknown token; the shard re-checks a known one.
    ///
    /// With a catalog directory (W2-ROUTES) an unknown token is refused here, before the use
    /// case and its per-IP rate limit run: W2-ROUTES applies the public routes' limiter before
    /// routing so token enumeration stays throttled (T7). A single-shard router always routes.
    pub async fn services_for_token(
        &self,
        kind: RoutingKeyKind,
        secret: &[u8],
    ) -> Result<TenantServices, AppError> {
        let key = hex::encode(Sha256::digest(secret));
        self.router
            .route(kind, &key)
            .await?
            .ok_or_else(AppError::not_found)
    }
}
