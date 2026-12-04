//! Prometheus metrics (decision A10): the `metrics` facade with the Prometheus exporter, served
//! at `/metrics` on `observability.metrics_addr` by every role.
//!
//! Skeleton: the recorder, the endpoint and the metric names. Streams record through the
//! `metrics` macros with these names (e.g. `metrics::counter!(UPLOAD_BYTES).increment(n)`).

use axum::Router;
use axum::http::header;
use axum::routing::get;
use metrics_exporter_prometheus::{PrometheusBuilder, PrometheusHandle};

/// Plaintext bytes received by uploads on this node (task 7.6).
pub const UPLOAD_BYTES: &str = "rustdrive_upload_bytes_total";
/// Plaintext bytes sent by downloads on this node (task 7.6).
pub const DOWNLOAD_BYTES: &str = "rustdrive_download_bytes_total";

/// Installs the process-wide recorder. Call once per process; a second call fails.
pub fn install_recorder() -> Result<PrometheusHandle, String> {
    let handle = PrometheusBuilder::new()
        .install_recorder()
        .map_err(|e| e.to_string())?;
    describe();
    Ok(handle)
}

fn describe() {
    metrics::describe_counter!(
        UPLOAD_BYTES,
        metrics::Unit::Bytes,
        "Plaintext bytes received by uploads on this node"
    );
    metrics::describe_counter!(
        DOWNLOAD_BYTES,
        metrics::Unit::Bytes,
        "Plaintext bytes sent by downloads on this node"
    );
}

/// `GET /metrics` in the Prometheus text format. Served on its own listener, never on the
/// public API port.
pub fn router(handle: PrometheusHandle) -> Router {
    Router::new().route(
        "/metrics",
        get(move || {
            let body = handle.render();
            async move { ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body) }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn metrics_endpoint_renders_recorded_counters() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            metrics::counter!(UPLOAD_BYTES).increment(42);
        });
        let res = router(handle)
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("rustdrive_upload_bytes_total 42"), "{text}");
    }
}
