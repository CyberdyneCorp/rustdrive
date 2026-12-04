//! What the HTTP layer needs from the running process.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustdrive_application::HealthProbe;
use rustdrive_application::Services;
use rustdrive_application::auth::RequestAuthenticator;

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
#[derive(Debug, Clone)]
pub struct AppState {
    /// Turns a request's bearer token and tenant header into a `RequestContext`.
    pub auth: Arc<dyn RequestAuthenticator>,
    pub services: Arc<Services>,
}
