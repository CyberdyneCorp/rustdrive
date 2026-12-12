//! CORS for a web app on another origin (`api.cors_allowed_origins`): preflights for the tus and
//! convention headers, the exposed response headers, and nothing for unlisted origins or when
//! CORS is off. (Regression: the API sent no CORS headers, so the browser blocked the web app
//! served on another port from every API call.)
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_http::{ApiState, AppState, cors, router};
use tower::ServiceExt;

const WEB: &str = "http://127.0.0.1:28080";
const TOKEN: &str = "member-token";

fn app(origins: &[&str]) -> axum::Router {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(TOKEN, world.ctx("alice"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services)),
    };
    let origins: Vec<_> = origins
        .iter()
        .map(|o| cors::parse_origin(o).unwrap())
        .collect();
    let app = router(health, state);
    match cors::layer(&origins) {
        Some(layer) => app.layer(layer),
        None => app,
    }
}

fn preflight(origin: &str, method: &str, headers: &str) -> Request<Body> {
    Request::builder()
        .method(Method::OPTIONS)
        .uri("/v1/uploads/0190a5e0-0000-7000-8000-000000000003")
        .header("origin", origin)
        .header("access-control-request-method", method)
        .header("access-control-request-headers", headers)
        .body(Body::empty())
        .unwrap()
}

fn header<'a>(res: &'a Response<Body>, name: &str) -> Option<&'a str> {
    res.headers().get(name).map(|v| v.to_str().unwrap())
}

#[tokio::test]
async fn a_listed_origin_may_send_tus_and_convention_headers() {
    let res = app(&[WEB])
        .oneshot(preflight(
            WEB,
            "PATCH",
            "authorization,content-type,tus-resumable,upload-offset,idempotency-key,if-match,x-rustdrive-consistency",
        ))
        .await
        .unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    assert_eq!(header(&res, "access-control-allow-origin"), Some(WEB));
    let allowed = header(&res, "access-control-allow-headers").unwrap();
    for name in [
        "authorization",
        "tus-resumable",
        "upload-offset",
        "idempotency-key",
        "rustdrive-link-password",
        "x-rustdrive-consistency",
    ] {
        assert!(allowed.contains(name), "{name} missing from {allowed}");
    }
    assert!(
        header(&res, "access-control-allow-methods")
            .unwrap()
            .contains("PATCH")
    );
    assert_eq!(header(&res, "access-control-allow-credentials"), None);
}

#[tokio::test]
async fn responses_to_a_listed_origin_expose_the_headers_the_app_reads() {
    let req = Request::builder()
        .uri("/v1/drives")
        .header("origin", WEB)
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    let res = app(&[WEB]).oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(header(&res, "access-control-allow-origin"), Some(WEB));
    let exposed = header(&res, "access-control-expose-headers").unwrap();
    for name in [
        "upload-offset",
        "location",
        "etag",
        "retry-after",
        "rustdrive-file-id",
        "x-rustdrive-consistency",
    ] {
        assert!(exposed.contains(name), "{name} missing from {exposed}");
    }
}

#[tokio::test]
async fn an_unlisted_origin_gets_no_cors_headers() {
    let res = app(&[WEB])
        .oneshot(preflight(
            "http://evil.example.com",
            "PATCH",
            "authorization",
        ))
        .await
        .unwrap();
    assert_eq!(header(&res, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn without_configured_origins_cors_is_off() {
    let res = app(&[])
        .oneshot(preflight(WEB, "PATCH", "authorization"))
        .await
        .unwrap();
    assert_eq!(header(&res, "access-control-allow-origin"), None);
}

/// The tus capabilities request: `OPTIONS /v1/uploads`, as the CLI sends it (no `Origin`).
fn capabilities(origin: Option<&str>) -> Request<Body> {
    let builder = Request::builder()
        .method(Method::OPTIONS)
        .uri("/v1/uploads")
        .header("authorization", format!("Bearer {TOKEN}"));
    let builder = match origin {
        Some(origin) => builder.header("origin", origin),
        None => builder,
    };
    builder.body(Body::empty()).unwrap()
}

/// Regression: with CORS on, tower-http answered every `OPTIONS` as a preflight, so the
/// capabilities request never reached the router and `rustdrive cp` of a file over 8 MiB failed
/// with "every chunk but the last must be a multiple of 5 MiB".
#[tokio::test]
async fn with_cors_on_the_tus_capabilities_request_reaches_the_router() {
    let res = app(&[WEB]).oneshot(capabilities(None)).await.unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    assert!(
        header(&res, "rustdrive-chunk-multiple").is_some(),
        "no chunk multiple: {:?}",
        res.headers()
    );
    assert!(header(&res, "tus-version").is_some());
    assert_eq!(header(&res, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn a_listed_origin_reads_the_tus_capabilities() {
    let res = app(&[WEB]).oneshot(capabilities(Some(WEB))).await.unwrap();
    assert!(res.status().is_success(), "{}", res.status());
    assert!(header(&res, "rustdrive-chunk-multiple").is_some());
    assert_eq!(header(&res, "access-control-allow-origin"), Some(WEB));
    let exposed = header(&res, "access-control-expose-headers").unwrap();
    assert!(exposed.contains("rustdrive-chunk-multiple"), "{exposed}");
}

#[tokio::test]
async fn an_unlisted_origin_reads_no_cors_headers_on_the_capabilities() {
    let res = app(&[WEB])
        .oneshot(capabilities(Some("https://evil.example")))
        .await
        .unwrap();
    assert_eq!(header(&res, "access-control-allow-origin"), None);
}
