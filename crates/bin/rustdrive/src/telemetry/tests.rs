//! The telemetry pipeline in process: the subscriber `init` installs, over a real router, a
//! local Sentry-protocol stub and a local webhook receiver (tasks 3.2 and 3.5).

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode};
use axum::routing::{get, post};
use opentelemetry::trace::{SpanId, Status, TraceContextExt as _};
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::trace::{SpanData, SpanExporter};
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

/// What reached the exporter behind [`otel::Redacting`].
#[derive(Debug, Clone, Default)]
struct Exported(Arc<Mutex<Vec<SpanData>>>);

impl SpanExporter for Exported {
    fn export(&self, batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        self.0.lock().unwrap().extend(batch);
        std::future::ready(Ok(()))
    }
}

impl Exported {
    fn named(&self, name: &str) -> Vec<SpanData> {
        let spans = self.0.lock().unwrap();
        spans.iter().filter(|s| s.name == name).cloned().collect()
    }
}

/// A provider sampling every trace, exporting each span as it ends through the redaction.
fn exporting() -> (SdkTracerProvider, Exported) {
    let exported = Exported::default();
    let provider = SdkTracerProvider::builder()
        .with_simple_exporter(otel::Redacting(exported.clone()))
        .build();
    (provider, exported)
}

const TRACEPARENT: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
const TRACE_ID: &str = "0af7651916cd43dd8448eb211c80319c";
const PARENT_ID: &str = "b7ad6b7169203331";

// tracing-opentelemetry copies an `error` field's text into the span status: it must pass the
// redaction like the attributes do, and so must a dynamic span name.
#[test]
fn an_error_status_and_a_span_name_are_redacted_before_export() {
    let (provider, exported) = exporting();
    let subscriber = tracing_subscriber::registry().with(otel::layer(&provider));
    tracing::subscriber::with_default(subscriber, || {
        let span = tracing::info_span!("work", otel.name = "GET Bearer abc.def");
        span.in_scope(|| tracing::error!(error = "Bearer abc.def rejected"));
    });
    let spans = exported.named("GET Bearer [redacted]");
    assert_eq!(spans.len(), 1, "{:?}", exported.0.lock().unwrap());
    let Status::Error { description } = &spans[0].status else {
        panic!("an error status: {:?}", spans[0].status);
    };
    assert!(!description.contains("abc.def"), "{description}");
    assert!(description.contains("Bearer [redacted]"), "{description}");
}

/// Through the real layer stack (client IP resolution outside the request middleware), a
/// trusted proxy's `traceparent` parents the request span and an untrusted peer's does not.
#[tokio::test]
async fn a_trusted_proxys_traceparent_parents_the_request_span() {
    trace_context::install(Box::new(otel::W3cPropagator::default()));
    let (provider, exported) = exporting();
    let subscriber = tracing_subscriber::registry().with(otel::layer(&provider));
    let _default = tracing::subscriber::set_default(subscriber);
    let app = rustdrive_http::with_middleware(Router::new().route("/v1/ping", get(|| async {})));
    let trusted = vec!["127.0.0.0/8".parse().unwrap()];
    let app = rustdrive_http::client_ip::layer(app, trusted);

    for peer in ["127.0.0.1:4000", "203.0.113.9:4000"] {
        let mut request = Request::get("/v1/ping")
            .header("traceparent", TRACEPARENT)
            .body(Body::empty())
            .unwrap();
        let peer: SocketAddr = peer.parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    let spans = exported.named("GET /v1/ping");
    assert_eq!(spans.len(), 2, "{spans:#?}");
    let (proxied, direct) = (&spans[0], &spans[1]);
    assert_eq!(proxied.span_context.trace_id().to_string(), TRACE_ID);
    assert_eq!(proxied.parent_span_id.to_string(), PARENT_ID);
    assert!(proxied.parent_span_is_remote);
    assert_ne!(direct.span_context.trace_id().to_string(), TRACE_ID);
    assert_eq!(direct.parent_span_id, SpanId::INVALID);
}

/// The hooks role's `hook.execute` span continues the trace of the `Run` frame.
#[test]
fn a_hook_run_continues_the_callers_trace() {
    trace_context::install(Box::new(otel::W3cPropagator::default()));
    let (provider, exported) = exporting();
    let subscriber = tracing_subscriber::registry().with(otel::layer(&provider));
    tracing::subscriber::with_default(subscriber, || {
        drop(crate::hooks::run_span(Some(TRACEPARENT)));
        drop(crate::hooks::run_span(None));
    });
    let spans = exported.named("hook.execute");
    assert_eq!(spans.len(), 2, "{spans:#?}");
    assert_eq!(spans[0].span_context.trace_id().to_string(), TRACE_ID);
    assert_eq!(spans[0].parent_span_id.to_string(), PARENT_ID);
    assert_ne!(spans[1].span_context.trace_id().to_string(), TRACE_ID);
}

#[test]
fn the_node_is_hostname_else_the_kernels_host_name_else_unknown() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("hostname");
    std::fs::write(&file, "node-b\n").unwrap();
    let file = file.to_str().unwrap();
    let missing = dir.path().join("missing");
    let missing = missing.to_str().unwrap();
    assert_eq!(host_name(Some("pod-1".into()), &[file]), "pod-1");
    assert_eq!(host_name(Some(" ".into()), &[missing, file]), "node-b");
    assert_eq!(host_name(None, &[missing]), "unknown");
}
