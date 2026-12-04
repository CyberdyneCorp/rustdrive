//! REST interface of the `api` role.
//!
//! Phase 0 serves only health and readiness; the drive API is added from phase 1 on. Every route
//! gets the same middleware: request IDs, sensitive-header redaction and request tracing.

mod health;
mod middleware;
mod problem;

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::Router;
use rustdrive_application::HealthProbe;
use tokio::net::TcpListener;

pub use middleware::REQUEST_ID_HEADER;

/// What the HTTP layer needs from the running process.
#[derive(Debug, Clone)]
pub struct ApiState {
    /// Dependencies `/readyz` checks.
    pub probes: Vec<Arc<dyn HealthProbe>>,
    /// Set when shutdown starts; `/readyz` then answers 503.
    pub draining: Arc<AtomicBool>,
    /// Upper bound for one probe.
    pub probe_timeout: Duration,
}

/// The api role's router, with middleware applied.
pub fn router(state: ApiState) -> Router {
    middleware::apply(health::routes(state).fallback(problem::not_found))
}

/// Serves `app` on `listener` until `stop` resolves, then lets in-flight requests finish.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(stop)
        .await
}
