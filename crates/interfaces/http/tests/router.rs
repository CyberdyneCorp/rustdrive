#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]
use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::{HealthProbe, ProbeError};
use rustdrive_http::{ApiState, AppState, REQUEST_ID_HEADER, router};
use tower::ServiceExt;

#[derive(Debug)]
struct Fixed {
    name: &'static str,
    ok: bool,
}

#[async_trait]
impl HealthProbe for Fixed {
    fn name(&self) -> &'static str {
        self.name
    }
    async fn check(&self) -> Result<(), ProbeError> {
        if self.ok {
            Ok(())
        } else {
            Err(ProbeError(
                "connect to db.internal:5432 as admin failed".into(),
            ))
        }
    }
}

fn state(db_ok: bool) -> ApiState {
    ApiState {
        probes: vec![
            Arc::new(Fixed {
                name: "database",
                ok: db_ok,
            }),
            Arc::new(Fixed {
                name: "blob_store",
                ok: true,
            }),
        ],
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    }
}

/// The api router over fakes; these tests are about health and middleware.
fn app(health: ApiState) -> axum::Router {
    let app = AppState {
        auth: Arc::new(FakeAuthenticator::default()),
        router: Arc::new(TenantRouter::single(FakeWorld::new().services)),
    };
    router(health, app)
}

async fn call(
    app: axum::Router,
    req: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, String) {
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes();
    (status, headers, String::from_utf8(body.to_vec()).unwrap())
}

fn get(path: &str) -> Request<Body> {
    Request::get(path).body(Body::empty()).unwrap()
}

#[tokio::test]
async fn healthz_is_alive() {
    let (status, _, body) = call(app(state(false)), get("/healthz")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("alive"));
}

#[tokio::test]
async fn readyz_ok_when_all_dependencies_are_up() {
    let (status, _, body) = call(app(state(true)), get("/readyz")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"ready\""));
}

#[tokio::test]
async fn readyz_names_the_failing_dependency_without_details() {
    let (status, _, body) = call(app(state(false)), get("/readyz")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("\"failing\":[\"database\"]"), "{body}");
    assert!(!body.contains("db.internal"), "host leaked: {body}");
    assert!(!body.contains("admin"), "user leaked: {body}");
}

#[tokio::test]
async fn readyz_is_unavailable_while_draining_but_healthz_stays_up() {
    let s = state(true);
    s.draining.store(true, Ordering::Release);
    let (status, _, body) = call(app(s.clone()), get("/readyz")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("draining"));
    let (status, _, _) = call(app(s), get("/healthz")).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn unknown_route_is_problem_json() {
    let (status, headers, body) = call(app(state(true)), get("/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(headers["content-type"], "application/problem+json");
    assert!(body.contains("\"status\":404"));
}

#[tokio::test]
async fn every_response_carries_a_request_id() {
    let (_, headers, _) = call(app(state(true)), get("/healthz")).await;
    let id = headers[REQUEST_ID_HEADER].to_str().unwrap();
    assert_eq!(id.len(), 36, "expected a UUID, got {id}");

    let req = Request::get("/healthz")
        .header(REQUEST_ID_HEADER, "client-trace-42")
        .body(Body::empty())
        .unwrap();
    let (_, headers, _) = call(app(state(true)), req).await;
    assert_eq!(headers[REQUEST_ID_HEADER], "client-trace-42");

    let req = Request::get("/healthz")
        .header(REQUEST_ID_HEADER, "bad id with spaces")
        .body(Body::empty())
        .unwrap();
    let (_, headers, _) = call(app(state(true)), req).await;
    assert_ne!(headers[REQUEST_ID_HEADER], "bad id with spaces");
}

#[tokio::test]
async fn in_flight_request_finishes_after_stop() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = app(state(true)).route(
        "/slow",
        axum::routing::get(|| async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            "done"
        }),
    );
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(rustdrive_http::serve(listener, app, async {
        let _ = stop_rx.await;
    }));
    let slow = tokio::spawn(async move {
        reqwest::get(format!("http://{addr}/slow"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    stop_tx.send(()).unwrap();
    assert_eq!(slow.await.unwrap(), "done");
    server.await.unwrap().unwrap();
}

/// Serves a probe route that echoes the client IP the public-token extractor sees, through the
/// production `serve` path.
async fn echo_client_ip(
    trusted: Option<Vec<rustdrive_http::client_ip::IpNet>>,
    xff: Option<&str>,
) -> String {
    use rustdrive_http::auth::PublicToken;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let probe = axum::Router::new().route(
        "/probe/{token}",
        axum::routing::get(|t: PublicToken| async move {
            t.client_ip.map(|ip| ip.to_string()).unwrap_or_default()
        }),
    );
    let probe = match trusted {
        Some(trusted) => rustdrive_http::client_ip::layer(probe, trusted),
        None => probe,
    };
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(rustdrive_http::serve(listener, probe, async {
        let _ = stop_rx.await;
    }));
    let token = "A".repeat(43);
    let mut req = reqwest::Client::new().get(format!("http://{addr}/probe/{token}"));
    if let Some(xff) = xff {
        req = req.header("x-forwarded-for", xff);
    }
    let seen = req.send().await.unwrap().text().await.unwrap();
    stop_tx.send(()).unwrap();
    server.await.unwrap().unwrap();
    seen
}

#[tokio::test]
async fn public_token_extractor_sees_the_peer_address_through_serve() {
    assert_eq!(echo_client_ip(None, None).await, "127.0.0.1");
    // Without trusted proxies the header is ignored.
    assert_eq!(
        echo_client_ip(Some(vec![]), Some("198.51.100.4")).await,
        "127.0.0.1"
    );
    let loopback = rustdrive_http::client_ip::parse_proxy("127.0.0.1").unwrap();
    assert_eq!(
        echo_client_ip(Some(vec![loopback]), Some("6.6.6.6, 198.51.100.4")).await,
        "198.51.100.4"
    );
}
