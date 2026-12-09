//! OpenTelemetry traces (decision S13): the tracer provider, its OTLP/HTTP exporter, the W3C
//! propagator the application uses for jobs and hook runs, and the `tracing` layer.
//!
//! The layer is installed whether or not a collector is configured, so log lines and error
//! reports always carry a trace ID and jobs continue their request's trace. Without
//! `observability.otlp_endpoint` nothing is sampled and the provider has no exporter: no span
//! leaves the process.

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

use anyhow::Context as _;
use opentelemetry::propagation::TextMapPropagator;
use opentelemetry::trace::{Status, TraceContextExt, TracerProvider as _};
use opentelemetry::{Context, KeyValue, Value};
use opentelemetry_otlp::{WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use opentelemetry_sdk::runtime::Tokio;
use opentelemetry_sdk::trace::span_processor_with_async_runtime::BatchSpanProcessor;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData, SpanExporter};
use rustdrive_application::trace_context::TracePropagator;
use tracing::Subscriber;
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{FilterExt, LevelFilter, filter_fn};
use tracing_subscriber::registry::LookupSpan;

use super::{Identity, redact};
use crate::config::ObservabilityConfig;

const TRACEPARENT: &str = "traceparent";

/// Spans that last as long as the process (`runtime.rs` wraps each role in one). They are not
/// exported, so requests, jobs and singleton ticks are the roots of their own traces.
const PROCESS_SPANS: [&str; 2] = ["role", "metrics"];

/// How long one export may take; a collector that does not answer loses the batch.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// The tracer provider for `config`: sampling `trace_sample_ratio` of new traces (a trace
/// started upstream keeps its decision) into a batch exporter when a collector is configured,
/// otherwise sampling nothing. Must be called inside the Tokio runtime.
pub fn provider(
    config: &ObservabilityConfig,
    identity: &Identity,
) -> anyhow::Result<SdkTracerProvider> {
    let builder = SdkTracerProvider::builder().with_resource(resource(config, identity));
    let Some(endpoint) = config.otlp_endpoint.as_deref() else {
        return Ok(builder.with_sampler(Sampler::AlwaysOff).build());
    };
    let exporter = Redacting(exporter(endpoint)?);
    let ratio = Sampler::TraceIdRatioBased(config.trace_sample_ratio);
    Ok(builder
        .with_sampler(Sampler::ParentBased(Box::new(ratio)))
        .with_span_processor(BatchSpanProcessor::builder(exporter, Tokio).build())
        .build())
}

/// `service.name` is the role list, `service.namespace` the setting, `service.instance.id` the
/// node.
fn resource(config: &ObservabilityConfig, identity: &Identity) -> Resource {
    Resource::builder_empty()
        .with_service_name(identity.service.clone())
        .with_attribute(KeyValue::new(
            "service.namespace",
            config.service_namespace.clone(),
        ))
        .with_attribute(KeyValue::new("service.instance.id", identity.node.clone()))
        .with_attribute(KeyValue::new("service.version", env!("CARGO_PKG_VERSION")))
        .build()
}

/// OTLP over HTTP/protobuf to `<endpoint>/v1/traces`, through a client that ignores proxy
/// environment variables: the collector is operator infrastructure, reached directly.
fn exporter(endpoint: &str) -> anyhow::Result<opentelemetry_otlp::SpanExporter> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(EXPORT_TIMEOUT)
        .build()
        .context("build the OTLP HTTP client")?;
    opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_http_client(client)
        .with_endpoint(traces_url(endpoint))
        .with_timeout(EXPORT_TIMEOUT)
        .build()
        .context("build the OTLP span exporter")
}

fn traces_url(endpoint: &str) -> String {
    format!("{}/v1/traces", endpoint.trim_end_matches('/'))
}

/// The `tracing` layer feeding `provider`: `info` spans and above, without the process spans.
pub fn layer<S>(provider: &SdkTracerProvider) -> impl Layer<S> + Send + Sync + 'static
where
    S: Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    let process_span = filter_fn(|meta| meta.is_span() && PROCESS_SPANS.contains(&meta.name()));
    tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("rustdrive"))
        .with_filter(LevelFilter::INFO.and(process_span.not()))
}

/// The trace and span IDs (lower-case hex) of the active OpenTelemetry context, if valid.
pub fn current_ids() -> Option<(String, String)> {
    let cx = Context::current();
    let span = cx.span();
    let ids = span.span_context();
    ids.is_valid()
        .then(|| (ids.trace_id().to_string(), ids.span_id().to_string()))
}

/// The W3C `traceparent` propagator the application uses (jobs, hook runs, requests from
/// trusted proxies). Only `traceparent` crosses: `tracestate` could carry a caller's data.
#[derive(Debug, Default)]
pub struct W3cPropagator(TraceContextPropagator);

impl TracePropagator for W3cPropagator {
    fn current(&self) -> Option<String> {
        let cx = tracing::Span::current().context();
        if !cx.span().span_context().is_valid() {
            return None;
        }
        let mut carrier = HashMap::new();
        self.0.inject_context(&cx, &mut carrier);
        carrier.remove(TRACEPARENT)
    }

    fn set_parent(&self, span: &tracing::Span, traceparent: &str) {
        let carrier = HashMap::from([(TRACEPARENT.to_owned(), traceparent.to_owned())]);
        let cx = self.0.extract(&carrier);
        if cx.span().span_context().is_valid() {
            // A span the layer does not see (filtered out) has no parent to set.
            let _ = span.set_parent(cx);
        }
    }
}

/// Applies the redaction deny list to every exported span: its name, attributes, events and
/// error status (`tracing-opentelemetry` copies an `error` field's text into the status).
#[derive(Debug)]
pub(crate) struct Redacting<E>(pub(crate) E);

impl<E: SpanExporter> SpanExporter for Redacting<E> {
    fn export(&self, mut batch: Vec<SpanData>) -> impl Future<Output = OTelSdkResult> + Send {
        for span in &mut batch {
            redact_span(span);
        }
        self.0.export(batch)
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.0.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.0.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.0.set_resource(resource);
    }
}

fn redact_span(span: &mut SpanData) {
    redact_text(&mut span.name);
    redact_attributes(&mut span.attributes);
    if let Status::Error { description } = &mut span.status {
        redact_text(description);
    }
    for event in &mut span.events.events {
        redact_attributes(&mut event.attributes);
        redact_text(&mut event.name);
    }
}

fn redact_text(text: &mut Cow<'static, str>) {
    let clean = match redact::text(text) {
        Cow::Owned(clean) => clean,
        Cow::Borrowed(_) => return,
    };
    *text = Cow::Owned(clean);
}

fn redact_attributes(attributes: &mut [KeyValue]) {
    for attribute in attributes {
        if let Some(clean) = redacted(attribute.key.as_str(), &attribute.value) {
            attribute.value = Value::from(clean);
        }
    }
}

/// The replacement of a string attribute that needs one.
fn redacted(name: &str, value: &Value) -> Option<String> {
    let Value::String(text) = value else {
        return redact::is_denied_name(name).then(|| redact::REDACTED.to_owned());
    };
    match redact::field(name, text.as_str()) {
        Cow::Borrowed(same) if same == text.as_str() => None,
        clean => Some(clean.into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_traces_url_is_the_signal_path_under_the_endpoint() {
        assert_eq!(
            traces_url("http://otel-collector:4318"),
            "http://otel-collector:4318/v1/traces"
        );
        assert_eq!(
            traces_url("http://otel-collector:4318/"),
            "http://otel-collector:4318/v1/traces"
        );
    }

    #[test]
    fn attributes_are_redacted_by_name_and_value() {
        let mut attributes = vec![
            KeyValue::new("token", "abc"),
            KeyValue::new("dek_len", 32_i64),
            KeyValue::new("error", "Bearer abc rejected"),
            KeyValue::new("path", "/v1/files"),
        ];
        redact_attributes(&mut attributes);
        let values: Vec<String> = attributes.iter().map(|a| a.value.to_string()).collect();
        assert_eq!(
            values,
            [
                "[redacted]",
                "[redacted]",
                "Bearer [redacted] rejected",
                "/v1/files"
            ]
        );
    }
}
