//! Runs alone in its own test binary: `tracing` caches per-callsite interest process-wide, so a
//! thread-local subscriber only sees every event when no other test runs concurrently.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::Request;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::{HealthProbe, ProbeError};
use rustdrive_http::{ApiState, AppState, REQUEST_ID_HEADER, router};
use tower::ServiceExt;

#[derive(Debug)]
struct Failing;

#[async_trait]
impl HealthProbe for Failing {
    fn name(&self) -> &'static str {
        "database"
    }
    async fn check(&self) -> Result<(), ProbeError> {
        Err(ProbeError("unreachable".into()))
    }
}

fn state() -> ApiState {
    ApiState {
        probes: vec![Arc::new(Failing)],
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    }
}

fn app_state() -> AppState {
    AppState {
        auth: Arc::new(FakeAuthenticator::default()),
        router: Arc::new(TenantRouter::single(FakeWorld::new().services)),
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "current_thread")]
async fn authorization_header_is_never_logged() {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::TRACE)
        .with_current_span(true)
        .with_span_list(true)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let req = Request::get("/readyz?token=also-secret")
        .header("authorization", "Bearer super-secret-token-value")
        .header("cookie", "session=cookie-secret")
        .body(Body::empty())
        .unwrap();
    let headers = router(state(), app_state())
        .oneshot(req)
        .await
        .unwrap()
        .headers()
        .clone();

    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.is_empty(), "expected request logs at trace level");
    assert!(
        !logs.contains("super-secret-token-value"),
        "token leaked: {logs}"
    );
    assert!(!logs.contains("cookie-secret"), "cookie leaked: {logs}");
    assert!(!logs.contains("also-secret"), "query string leaked: {logs}");
    let id = headers[REQUEST_ID_HEADER].to_str().unwrap();
    assert!(logs.contains(id), "request ID missing from logs: {logs}");

    // Public routes carry their credential in the path (decision B8): the logs show the route
    // template, never the token, and never the link password header.
    captured.0.lock().unwrap().clear();
    let token = "TOKENsecretTOKENsecretTOKENsecretTOKENsecre";
    assert_eq!(token.len(), 43);
    for path in [
        format!("/v1/s/{token}"),
        format!("/v1/s/{token}/content"),
        format!("/v1/r/{token}"),
        format!("/v1/s/{token}/no-such-route"),
    ] {
        let req = Request::get(path.as_str())
            .header("rustdrive-link-password", "link-password-secret")
            .body(Body::empty())
            .unwrap();
        router(state(), app_state()).oneshot(req).await.unwrap();
    }
    let req = Request::post(format!("/v1/r/{token}/uploads"))
        .body(Body::from("x"))
        .unwrap();
    router(state(), app_state()).oneshot(req).await.unwrap();

    let logs = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    assert!(!logs.is_empty(), "expected request logs at trace level");
    assert!(!logs.contains("TOKENsecret"), "link token leaked: {logs}");
    assert!(
        !logs.contains("link-password-secret"),
        "link password leaked: {logs}"
    );
    assert!(
        logs.contains("/v1/s/{token}/content"),
        "route template missing from logs: {logs}"
    );
}
