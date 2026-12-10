//! `/healthz` (liveness) and `/readyz` (readiness). Both are unauthenticated and reveal only
//! dependency names, never versions, hosts or error details.
//!
//! Every readiness check also sets the gauge [`READY`]`{dependency}` (1 ready, 0 not), so
//! `/metrics` reports what readiness last saw (decision S10 of phase 7). A shard's own probe
//! (`shard:<id>`) adds that `shard` label (phase 8, decision T22).

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::{Router, routing::get};
use futures::future::join_all;
use rustdrive_application::HealthProbe;
use serde::Serialize;

use crate::ApiState;

/// `rustdrive_ready{dependency}`: 1 while the named dependency is ready, 0 otherwise.
pub const READY: &str = "rustdrive_ready";

/// Describes [`READY`] to the installed recorder.
pub(crate) fn describe() {
    metrics::describe_gauge!(
        READY,
        "1 while the named dependency of this node's roles is reachable, 0 otherwise"
    );
}

pub(crate) fn routes(state: ApiState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(state)
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
}

async fn healthz() -> Json<Health> {
    Json(Health { status: "alive" })
}

#[derive(Default, Serialize)]
struct Readiness {
    status: &'static str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    checks: BTreeMap<&'static str, &'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    failing: Vec<&'static str>,
    /// Failing dependencies that do not gate readiness ([`HealthProbe::gates_readiness`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    degraded: Vec<&'static str>,
}

async fn readyz(State(state): State<ApiState>) -> Response {
    if state.draining.load(Ordering::Acquire) {
        let body = Readiness {
            status: "draining",
            ..Readiness::default()
        };
        return (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    }
    let results = check_all(&state).await;
    let mut body = Readiness {
        status: "ready",
        ..Readiness::default()
    };
    for (probe, (name, ok)) in state.probes.iter().zip(results) {
        let outcome = match (ok, probe.gates_readiness()) {
            (true, _) => "ok",
            (false, true) => {
                body.failing.push(name);
                "failing"
            }
            (false, false) => {
                body.degraded.push(name);
                "degraded"
            }
        };
        body.checks.insert(name, outcome);
    }
    if body.failing.is_empty() {
        return (StatusCode::OK, Json(body)).into_response();
    }
    body.status = "not_ready";
    (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response()
}

/// Runs every probe of `state` at once, each bounded by its timeout, and records [`READY`]
/// for each: `(name, ready)` per probe, in probe order.
pub async fn check_all(state: &ApiState) -> Vec<(&'static str, bool)> {
    let checks = state
        .probes
        .iter()
        .map(|probe| check(probe.as_ref(), state.probe_timeout));
    let results = join_all(checks).await;
    for (name, ok) in &results {
        ready_gauge(name).set(if *ok { 1.0 } else { 0.0 });
    }
    results
}

/// [`READY`] of `dependency`, with the `shard` label when it is one shard's probe.
fn ready_gauge(dependency: &'static str) -> metrics::Gauge {
    if let Some(shard) = dependency.strip_prefix("shard:") {
        metrics::gauge!(READY, "dependency" => dependency, "shard" => shard)
    } else {
        metrics::gauge!(READY, "dependency" => dependency)
    }
}

#[allow(
    clippy::cognitive_complexity,
    reason = "clippy counts expanded tracing macros; SonarSource cognitive complexity is 1"
)]
async fn check(probe: &dyn HealthProbe, timeout: Duration) -> (&'static str, bool) {
    let name = probe.name();
    let ok = match tokio::time::timeout(timeout, probe.check()).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            tracing::warn!(dependency = name, error = %err, "readiness probe failed");
            false
        }
        Err(_) => {
            tracing::warn!(dependency = name, "readiness probe timed out");
            false
        }
    };
    (name, ok)
}
