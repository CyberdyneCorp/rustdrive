//! The telemetry pipeline in process: the subscriber `init` installs, over a real router, a
//! local Sentry-protocol stub and a local webhook receiver (tasks 3.2 and 3.5).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::post;
use opentelemetry::trace::TraceContextExt as _;
use rustdrive_application::AppError;
use rustdrive_application::ports::{EgressClient, EgressMethod, EgressRequest};
use rustdrive_application::trace_context;
use rustdrive_domain::EgressAllowlist;
use rustdrive_http::ApiError;
use secrecy::SecretString;
use serde_json::Value;
use tower::ServiceExt;

use super::*;
use crate::config::Config;

const TOKEN: &str = "telemetry-test-token-value";
const BODY: &str = "fixture plaintext of the forced failure";

/// Everything written to it, shared with the test.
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

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

impl Captured {
    fn lines(&self) -> Vec<Value> {
        let text = String::from_utf8(self.0.lock().unwrap().clone()).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
}

/// A local server recording every request it receives, answering `200 {}`.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<(HeaderMap, Bytes)>>>);

impl Recorder {
    async fn start(&self, path: &str) -> String {
        let seen = self.clone();
        let app = Router::new().route(
            path,
            post(move |headers: HeaderMap, body: Bytes| async move {
                seen.0.lock().unwrap().push((headers, body));
                "{}"
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        format!("127.0.0.1:{}", addr.port())
    }

    fn received(&self) -> Vec<(HeaderMap, Bytes)> {
        self.0.lock().unwrap().clone()
    }
}

fn identity() -> Identity {
    Identity {
        service: "api".into(),
        node: "node-a".into(),
    }
}

async fn forced_failure(_body: String) -> Result<(), ApiError> {
    Err(ApiError(AppError::internal("forced failure for the test")))
}

/// The event JSON of a Sentry envelope: header line, item header line, payload.
fn envelope_event(body: &[u8]) -> Value {
    let text = String::from_utf8_lossy(body);
    let payload = text.lines().nth(2).expect("an item payload");
    serde_json::from_str(payload).unwrap()
}

// One request through the real middleware and error mapper; the stub runs on another thread of
// the runtime while the test thread waits for the client to flush.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_forced_500_carries_one_trace_id_in_its_log_line_and_its_error_report() {
    let stub = Recorder::default();
    let host = stub.start("/api/{project}/envelope/").await;
    let mut config = Config::default();
    config.observability.sentry_dsn = Some(SecretString::from(format!("http://public@{host}/1")));
    let provider = otel::provider(&config.observability, &identity()).unwrap();
    let guard = sentry::init(&config.observability, &identity()).expect("a Sentry client");
    let logs = Captured::default();
    let subscriber = subscriber(&config, &identity(), &provider, true, logs.clone());
    let _default = tracing::subscriber::set_default(subscriber);

    let app =
        rustdrive_http::with_middleware(Router::new().route("/v1/boom", post(forced_failure)));
    let request = Request::post("/v1/boom")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("cookie", "session=cookie-secret")
        .body(Body::from(BODY))
        .unwrap();
    let response = app.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    drop(guard); // flushes the report

    let lines = logs.lines();
    let failed = lines
        .iter()
        .find(|l| l["message"] == "request failed")
        .expect("the failure is logged");
    let trace_id = failed["trace_id"].as_str().expect("a trace ID").to_owned();
    assert_eq!(trace_id.len(), 32);
    assert_eq!(failed["role"], "api");
    assert_eq!(failed["node"], "node-a");
    assert_eq!(failed["path"], "/v1/boom");
    assert!(
        failed["request_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );

    let reports = stub.received();
    assert_eq!(reports.len(), 1, "one error report");
    let event = envelope_event(&reports[0].1);
    assert_eq!(event["tags"]["trace_id"], trace_id.as_str());
    assert_eq!(event["contexts"]["trace"]["trace_id"], trace_id.as_str());
    let sent = String::from_utf8_lossy(&reports[0].1);
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    for leaked in [TOKEN, "cookie-secret", BODY] {
        assert!(!sent.contains(leaked), "{leaked} reached Sentry: {sent}");
        assert!(!logged.contains(leaked), "{leaked} was logged: {logged}");
    }
    assert!(event.get("request").is_none(), "{event}");
}

#[test]
fn nothing_is_reported_without_a_dsn() {
    let config = Config::default();
    assert!(sentry::init(&config.observability, &identity()).is_none());
}

#[tokio::test]
async fn without_a_collector_ids_exist_but_nothing_is_sampled() {
    let config = Config::default();
    let provider = otel::provider(&config.observability, &identity()).unwrap();
    let logs = Captured::default();
    let subscriber = subscriber(&config, &identity(), &provider, false, logs.clone());
    let _default = tracing::subscriber::set_default(subscriber);
    let span = tracing::info_span!("request");
    span.in_scope(|| tracing::info!(password = "hunter2", "inside"));
    let line = logs.lines().pop().unwrap();
    assert_eq!(line["password"], redact::REDACTED);
    assert_eq!(line["span"], "request");
    assert!(line["trace_id"].as_str().is_some(), "{line}");
    let cx = tracing_opentelemetry::OpenTelemetrySpanExt::context(&span);
    assert!(!cx.span().span_context().is_sampled());
}

/// Webhook receivers belong to tenants and must not learn internal trace IDs: even inside a
/// sampled trace, with the propagator installed, a delivery carries no trace context.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn webhook_deliveries_carry_no_trace_header() {
    let receiver = Recorder::default();
    let host = receiver.start("/hook").await;
    let mut config = Config::default();
    config.observability.otlp_endpoint = Some("http://127.0.0.1:9".into());
    config.observability.trace_sample_ratio = 1.0;
    let provider = otel::provider(&config.observability, &identity()).unwrap();
    let subscriber = subscriber(&config, &identity(), &provider, false, Captured::default());
    let _default = tracing::subscriber::set_default(subscriber);
    trace_context::install(Box::new(otel::W3cPropagator::default()));
    let egress = rustdrive_egress::EgressGuard::new(rustdrive_egress::EgressSettings {
        allow_private_targets: true,
        allow_http: true,
        timeout: Duration::from_secs(5),
        ..rustdrive_egress::EgressSettings::default()
    })
    .unwrap();

    let span = tracing::info_span!("job");
    let sent = async {
        let traceparent = trace_context::current().expect("a sampled trace");
        assert!(traceparent.ends_with("-01"), "{traceparent}");
        let body = Bytes::from_static(b"{}");
        let headers = rustdrive_application::usecases::webhooks::sign::headers(
            &[7; 32],
            "msg_1",
            rustdrive_domain::Timestamp::UNIX_EPOCH,
            &body,
        );
        egress
            .send(EgressRequest {
                allowlist: EgressAllowlist::any(),
                method: EgressMethod::Post,
                url: format!("http://{host}/hook"),
                headers,
                body,
            })
            .await
            .unwrap()
    };
    tracing::Instrument::instrument(sent, span).await;
    let _ = provider.shutdown();

    let deliveries = receiver.received();
    assert_eq!(deliveries.len(), 1);
    let names: Vec<&str> = deliveries[0]
        .0
        .keys()
        .map(axum::http::HeaderName::as_str)
        .collect();
    assert!(names.contains(&"webhook-signature"), "{names:?}");
    for header in ["traceparent", "tracestate", "baggage"] {
        assert!(!names.contains(&header), "{header} in {names:?}");
    }
}
