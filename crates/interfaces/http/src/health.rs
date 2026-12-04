//! `/healthz` (liveness) and `/readyz` (readiness). Both are unauthenticated and reveal only
//! dependency names, never versions, hosts or error details.

use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use axum::{Router, routing::get};
use futures::future::join_all;
use serde::Serialize;

use crate::ApiState;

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

#[derive(Serialize)]
struct Readiness {
    status: &'static str,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    checks: BTreeMap<&'static str, &'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    failing: Vec<&'static str>,
}

async fn readyz(State(state): State<ApiState>) -> Response {
    if state.draining.load(Ordering::Acquire) {
        let body = Readiness {
            status: "draining",
            checks: BTreeMap::new(),
            failing: Vec::new(),
        };
        return (StatusCode::SERVICE_UNAVAILABLE, Json(body)).into_response();
    }
    let results = join_all(state.probes.iter().map(|probe| async {
        let outcome = tokio::time::timeout(state.probe_timeout, probe.check()).await;
        let ok = match outcome {
            Ok(Ok(())) => true,
            Ok(Err(err)) => {
                tracing::warn!(dependency = probe.name(), error = %err, "readiness probe failed");
                false
            }
            Err(_) => {
                tracing::warn!(dependency = probe.name(), "readiness probe timed out");
                false
            }
        };
        (probe.name(), ok)
    }))
    .await;
    let failing: Vec<_> = results
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(n, _)| *n)
        .collect();
    let checks = results
        .iter()
        .map(|(n, ok)| (*n, if *ok { "ok" } else { "failing" }))
        .collect();
    let (code, status) = if failing.is_empty() {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not_ready")
    };
    (
        code,
        Json(Readiness {
            status,
            checks,
            failing,
        }),
    )
        .into_response()
}
