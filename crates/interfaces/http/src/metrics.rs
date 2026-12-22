//! Prometheus metrics (decision A10): the `metrics` facade with the Prometheus exporter, served
//! at `/metrics` on `observability.metrics_addr` by every role.
//!
//! The recorder, the endpoint and the names of the metrics this crate records. The contract of
//! every metric is `deploy/observability/metrics.yaml` (phase 7, S12); the names recorded by
//! the core are in [`rustdrive_application::metrics`]. Gauges that need a query (the job queue,
//! the pools) are refreshed when `/metrics` is scraped, through [`on_scrape`].

use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::http::header;
use axum::routing::get;
use futures::future::BoxFuture;
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};

pub use rustdrive_application::metrics::{DOWNLOAD_BYTES, UPLOAD_BYTES};

/// HTTP requests answered, by `role`, `route`, `method` and `status_class`.
pub const HTTP_REQUESTS: &str = "rustdrive_http_requests_total";
/// HTTP request duration until the response head, by `role`, `route` and `method`.
pub const HTTP_REQUEST_DURATION: &str = "rustdrive_http_request_duration_seconds";
/// Open change-feed SSE streams on this node.
pub const SSE_STREAMS: &str = "rustdrive_sse_streams";

/// Buckets of [`HTTP_REQUEST_DURATION`], in seconds (the contract's; 0.15 is the listing
/// target).
pub const HTTP_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.15, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

/// How long one scrape hook may run; a slow query must not hold the scrape.
const HOOK_TIMEOUT: Duration = Duration::from_secs(2);

/// Installs the process-wide recorder. Call once per process; a second call fails.
pub fn install_recorder() -> Result<PrometheusHandle, String> {
    let handle = builder()?.install_recorder().map_err(|e| e.to_string())?;
    describe();
    Ok(handle)
}

/// The exporter with the contract's histogram buckets; other histograms render as summaries.
fn builder() -> Result<PrometheusBuilder, String> {
    use rustdrive_application::insights::metrics as insights;
    use rustdrive_application::quota::metrics as quota;
    use rustdrive_application::tenancy::moves;
    use rustdrive_application::thumbnails::metrics as thumbnails;
    let buckets = [
        (HTTP_REQUEST_DURATION, HTTP_BUCKETS),
        (
            rustdrive_application::metrics::AUTHZ_CHECK_DURATION,
            rustdrive_application::metrics::AUTHZ_BUCKETS,
        ),
        (moves::STEP_SECONDS, moves::STEP_BUCKETS),
        (moves::FENCED_SECONDS, moves::FENCED_BUCKETS),
        (quota::DRIFT_BYTES, quota::DRIFT_BUCKETS),
        (quota::RECONCILE_SECONDS, quota::RECONCILE_BUCKETS),
        (thumbnails::DURATION, thumbnails::DURATION_BUCKETS),
        (insights::DURATION, insights::DURATION_BUCKETS),
    ];
    buckets
        .into_iter()
        .try_fold(PrometheusBuilder::new(), |builder, (name, values)| {
            builder.set_buckets_for_metric(Matcher::Full(name.to_owned()), values)
        })
        .map_err(|e| e.to_string())
}

fn describe() {
    use metrics::{Unit, describe_counter, describe_gauge, describe_histogram};
    rustdrive_application::metrics::describe();
    rustdrive_application::retention::metrics::describe_refusals();
    rustdrive_application::thumbnails::metrics::register_api_metrics();
    describe_counter!(
        HTTP_REQUESTS,
        "HTTP requests answered, by role, route template, method and status class"
    );
    describe_histogram!(
        HTTP_REQUEST_DURATION,
        Unit::Seconds,
        "HTTP request duration until the response head, by role, route template and method"
    );
    describe_gauge!(SSE_STREAMS, "Open change-feed SSE streams on this node");
}

/// Work run before each scrape renders, such as refreshing a gauge from a query.
pub type ScrapeHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

static HOOKS: LazyLock<Mutex<Vec<ScrapeHook>>> = LazyLock::new(Mutex::default);

/// Runs `hook` before every scrape of this process's `/metrics` (process-wide, like the
/// recorder). A hook that takes longer than 2 s is cut off and the scrape goes on.
pub fn on_scrape(hook: impl Fn() -> BoxFuture<'static, ()> + Send + Sync + 'static) {
    HOOKS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Arc::new(hook));
}

/// Runs the hooks concurrently, each bounded by [`HOOK_TIMEOUT`].
async fn run_hooks(hooks: Vec<ScrapeHook>) {
    let runs = hooks.iter().map(|hook| async move {
        if tokio::time::timeout(HOOK_TIMEOUT, hook()).await.is_err() {
            tracing::warn!("a metrics refresh took longer than {HOOK_TIMEOUT:?}; skipped");
        }
    });
    futures::future::join_all(runs).await;
}

/// `GET /metrics` in the Prometheus text format, after the [`on_scrape`] hooks. Served on its
/// own listener, never on the public API port.
pub fn router(handle: PrometheusHandle) -> Router {
    Router::new().route(
        "/metrics",
        get(move || {
            let handle = handle.clone();
            let hooks = HOOKS.lock().unwrap_or_else(PoisonError::into_inner).clone();
            async move {
                run_hooks(hooks).await;
                let body = handle.render();
                ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], body)
            }
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    async fn scrape(handle: PrometheusHandle) -> String {
        let res = router(handle)
            .oneshot(Request::get("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let body = res.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn metrics_endpoint_renders_recorded_counters() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            metrics::counter!(UPLOAD_BYTES).increment(42);
        });
        let text = scrape(handle).await;
        assert!(text.contains("rustdrive_upload_bytes_total 42"), "{text}");
    }

    #[tokio::test]
    async fn every_scrape_runs_the_hooks_first() {
        static RUNS: AtomicUsize = AtomicUsize::new(0);
        on_scrape(|| {
            Box::pin(async {
                RUNS.fetch_add(1, Ordering::SeqCst);
            })
        });
        let handle = PrometheusBuilder::new().build_recorder().handle();
        scrape(handle.clone()).await;
        scrape(handle).await;
        assert!(RUNS.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn contract_histograms_get_buckets() {
        let recorder = builder().unwrap().build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            metrics::histogram!(HTTP_REQUEST_DURATION, "role" => "api").record(0.12);
        });
        let text = handle.render();
        let bucket = "rustdrive_http_request_duration_seconds_bucket{role=\"api\",le=\"0.15\"} 1";
        assert!(text.contains(bucket), "{text}");
    }
}
