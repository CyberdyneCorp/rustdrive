//! Per-route request metrics (phase 7, S12): `rustdrive_http_requests_total` and
//! `rustdrive_http_request_duration_seconds`, mounted on the router of every role that serves
//! HTTP (`api`, `s3`, `dav`, `mcp`, `sites`).
//!
//! Label cardinality is bounded: `route` is the matched path template (`/v1/files/{id}`), never
//! the raw path, and `fallback` for requests no route matched (S3 dispatches everything through
//! its fallback); `method` is one of the HTTP and WebDAV methods, else `other`.

use std::time::Instant;

use axum::Router;
use axum::extract::{MatchedPath, Request};
use axum::http::{Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use rustdrive_application::metrics::{Interface, record_cache_lookups, register_interfaces};

use crate::metrics::{HTTP_REQUEST_DURATION, HTTP_REQUESTS, SSE_STREAMS};

/// The `route` of a request no route matched.
pub const FALLBACK_ROUTE: &str = "fallback";

/// A role that serves HTTP: the `role` label, and the interfaces its transfers count under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServedRole {
    Api,
    S3,
    Dav,
    Mcp,
    Sites,
}

impl ServedRole {
    pub fn as_str(self) -> &'static str {
        match self {
            ServedRole::Api => "api",
            ServedRole::S3 => "s3",
            ServedRole::Dav => "dav",
            ServedRole::Mcp => "mcp",
            ServedRole::Sites => "sites",
        }
    }

    /// The throughput interfaces of the role: the api role also serves share links and file
    /// requests.
    pub fn interfaces(self) -> &'static [Interface] {
        match self {
            ServedRole::Api => &[Interface::Api, Interface::Share],
            ServedRole::S3 => &[Interface::S3],
            ServedRole::Dav => &[Interface::Dav],
            ServedRole::Mcp => &[Interface::Mcp],
            ServedRole::Sites => &[Interface::Sites],
        }
    }
}

/// Exposes the series of `role` at 0, so a node's first scrape lists them before any traffic:
/// its throughput counters, the decision-cache lookups and, on the api role, the open SSE
/// streams. The binary calls it once per role, after installing the recorder. The sites role
/// serves published snapshots with no authorization, so it has no cache lookups.
pub fn register(role: ServedRole) {
    register_interfaces(role.interfaces());
    if role == ServedRole::Sites {
        return;
    }
    // Every role that serves HTTP checks authorization; without a decision cache
    // (`authz.backend = "postgres"`) its lookups stay at 0.
    record_cache_lookups(0, 0);
    if role == ServedRole::Api {
        metrics::gauge!(SSE_STREAMS).set(0.0);
    }
}

/// `router` recording every request under `role`. Apply it last, after every route is merged:
/// routes added afterwards are not measured.
pub fn layer(router: Router, role: ServedRole) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        record(role, request, next)
    }))
}

async fn record(role: ServedRole, request: Request, next: Next) -> Response {
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map_or(FALLBACK_ROUTE, MatchedPath::as_str)
        .to_owned();
    let method = method_label(request.method());
    let started = Instant::now();
    let response = next.run(request).await;
    let elapsed = started.elapsed().as_secs_f64();
    let status = status_class(response.status());
    let role = role.as_str();
    metrics::counter!(
        HTTP_REQUESTS,
        "role" => role,
        "route" => route.clone(),
        "method" => method,
        "status_class" => status,
    )
    .increment(1);
    metrics::histogram!(
        HTTP_REQUEST_DURATION,
        "role" => role,
        "route" => route,
        "method" => method,
    )
    .record(elapsed);
    response
}

/// The methods the roles serve (HTTP and WebDAV); anything else is `other`.
const METHODS: [&str; 16] = [
    "GET",
    "HEAD",
    "POST",
    "PUT",
    "PATCH",
    "DELETE",
    "OPTIONS",
    "TRACE",
    "PROPFIND",
    "PROPPATCH",
    "MKCOL",
    "COPY",
    "MOVE",
    "LOCK",
    "UNLOCK",
    "REPORT",
];

fn method_label(method: &Method) -> &'static str {
    METHODS
        .into_iter()
        .find(|m| *m == method.as_str())
        .unwrap_or("other")
}

fn status_class(status: StatusCode) -> &'static str {
    match status.as_u16() {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::routing::get;
    use metrics_exporter_prometheus::PrometheusBuilder;
    use tower::ServiceExt;

    async fn call(app: &Router, method: &str, uri: &str) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        app.clone().oneshot(request).await.unwrap();
    }

    #[tokio::test]
    async fn requests_are_labelled_by_route_template_not_path() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _guard = metrics::set_default_local_recorder(&recorder);
        let app = Router::new().route(
            "/v1/files/{id}",
            get(|| async { StatusCode::OK }).post(|| async { StatusCode::CONFLICT }),
        );
        let app = layer(app, ServedRole::Api);
        call(&app, "GET", "/v1/files/a").await;
        call(&app, "GET", "/v1/files/b").await;
        call(&app, "POST", "/v1/files/c").await;
        call(&app, "GET", "/nowhere/42").await;
        call(&app, "BREW", "/v1/files/d").await;

        let text = handle.render();
        let series = |labels: &str, value: u32| {
            let line = format!("{HTTP_REQUESTS}{{{labels}}} {value}");
            assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
        };
        series(
            r#"role="api",route="/v1/files/{id}",method="GET",status_class="2xx""#,
            2,
        );
        series(
            r#"role="api",route="/v1/files/{id}",method="POST",status_class="4xx""#,
            1,
        );
        series(
            r#"role="api",route="fallback",method="GET",status_class="4xx""#,
            1,
        );
        series(
            r#"role="api",route="/v1/files/{id}",method="other",status_class="4xx""#,
            1,
        );
        assert!(!text.contains("/v1/files/a"), "no raw paths");
        assert!(text.contains(HTTP_REQUEST_DURATION), "{text}");
        assert!(
            !text.contains("rustdrive_upload_bytes_total"),
            "layer() registers nothing"
        );
    }

    #[tokio::test]
    async fn register_exposes_the_series_of_a_role_at_zero() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _guard = metrics::set_default_local_recorder(&recorder);
        register(ServedRole::S3);
        let text = handle.render();
        assert!(
            text.contains(r#"rustdrive_download_bytes_total{interface="s3"} 0"#),
            "{text}"
        );
        assert!(!text.contains(SSE_STREAMS), "only the api role streams");

        register(ServedRole::Api);
        let text = handle.render();
        for line in [
            r#"rustdrive_upload_bytes_total{interface="share"} 0"#,
            r#"rustdrive_download_bytes_total{interface="api"} 0"#,
            "rustdrive_sse_streams 0",
        ] {
            assert!(text.lines().any(|l| l == line), "{line} in\n{text}");
        }
        assert!(
            text.contains("rustdrive_authz_cache_requests_total"),
            "{text}"
        );
    }

    #[test]
    fn status_classes() {
        let classes =
            [101, 204, 308, 429, 503].map(|c| status_class(StatusCode::from_u16(c).unwrap()));
        assert_eq!(classes, ["1xx", "2xx", "3xx", "4xx", "5xx"]);
    }
}
