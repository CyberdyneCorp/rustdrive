//! The observability listener's router (decision S10 of phase 7): `/metrics`, `/healthz` and
//! `/readyz` together, readiness recorded as `rustdrive_ready{dependency}`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::{HealthProbe, ProbeError};
use rustdrive_http::{ApiState, check_readiness, observability_router};
use tower::ServiceExt;

#[derive(Debug)]
struct Switch {
    name: &'static str,
    up: Arc<AtomicBool>,
}

#[async_trait]
impl HealthProbe for Switch {
    fn name(&self) -> &'static str {
        self.name
    }

    async fn check(&self) -> Result<(), ProbeError> {
        if self.up.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(ProbeError("down".into()))
        }
    }
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, String) {
    let req = Request::get(path).body(Body::empty()).unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

/// One test: the recorder is process-wide.
#[tokio::test]
async fn readiness_is_served_and_recorded_next_to_the_metrics() {
    let recorder = rustdrive_http::metrics::install_recorder().unwrap();
    let kms = Arc::new(AtomicBool::new(true));
    let state = ApiState {
        probes: vec![
            Arc::new(Switch {
                name: "database",
                up: Arc::new(AtomicBool::new(true)),
            }),
            Arc::new(Switch {
                name: "kms",
                up: kms.clone(),
            }),
        ],
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let app = observability_router(recorder, state.clone());

    let (status, body) = get(&app, "/readyz").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, metrics) = get(&app, "/metrics").await;
    assert!(
        metrics.contains("rustdrive_ready{dependency=\"kms\"} 1"),
        "{metrics}"
    );

    kms.store(false, Ordering::SeqCst);
    let (status, body) = get(&app, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("\"failing\":[\"kms\"]"), "{body}");
    let (status, _) = get(&app, "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    let (_, metrics) = get(&app, "/metrics").await;
    assert!(
        metrics.contains("rustdrive_ready{dependency=\"kms\"} 0"),
        "{metrics}"
    );
    assert!(
        metrics.contains("rustdrive_ready{dependency=\"database\"} 1"),
        "{metrics}"
    );

    // Without a request, a refresh records the change too.
    kms.store(true, Ordering::SeqCst);
    assert_eq!(
        check_readiness(&state).await,
        [("database", true), ("kms", true)]
    );
    let (_, metrics) = get(&app, "/metrics").await;
    assert!(
        metrics.contains("rustdrive_ready{dependency=\"kms\"} 1"),
        "{metrics}"
    );

    state.draining.store(true, Ordering::SeqCst);
    let (status, body) = get(&app, "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("draining"), "{body}");
}
