//! Error reports to Sentry (decision S13, open question 3): off without
//! `observability.sentry_dsn`; with it, every `error` event and every panic becomes a Sentry
//! event carrying the OpenTelemetry trace ID of the request or job it happened in, so the
//! report and the log line can be matched.
//!
//! Nothing personal leaves the process: `send_default_pii` is off, request data, cookies,
//! headers, the query string, breadcrumbs and the user are dropped, and every tag, extra and
//! context field goes through the redaction deny list ([`super::redact`]).

use std::borrow::Cow;
use std::sync::Arc;

use secrecy::ExposeSecret;
use sentry::integrations::tracing::ErrorLayer;
use sentry::protocol::{Context, Event, TraceContext, Value};
use sentry::{ClientInitGuard, ClientOptions};
use tracing::Subscriber;
use tracing_subscriber::Layer;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::registry::LookupSpan;

use super::{Identity, otel, redact};
use crate::config::ObservabilityConfig;

/// Starts the Sentry client when a DSN is configured; dropping the guard flushes it.
pub fn init(config: &ObservabilityConfig, identity: &Identity) -> Option<ClientInitGuard> {
    let dsn = config
        .sentry_dsn
        .as_ref()?
        .expose_secret()
        .trim()
        .parse()
        .ok()?;
    Some(sentry::init(options(dsn, identity)))
}

fn options(dsn: sentry::types::Dsn, identity: &Identity) -> ClientOptions {
    let mut options = ClientOptions::default();
    options.dsn = Some(dsn);
    options.release = Some(Cow::Borrowed(env!("CARGO_PKG_VERSION")));
    options.server_name = Some(Cow::Owned(identity.node.clone()));
    options.send_default_pii = false;
    options.max_breadcrumbs = 0;
    options.before_send = Some(Arc::new(|event| Some(scrub(event))));
    options
}

/// `error` events become Sentry events; nothing else does.
pub fn layer<S>() -> impl Layer<S> + Send + Sync + 'static
where
    S: Subscriber + for<'a> LookupSpan<'a> + Send + Sync,
{
    ErrorLayer::new().with_filter(LevelFilter::ERROR)
}

/// The event as sent: tied to the current trace and scrubbed. `before_send` runs on the thread
/// that captured the event, inside the span the error happened in.
pub fn scrub(mut event: Event<'static>) -> Event<'static> {
    if let Some((trace_id, span_id)) = otel::current_ids() {
        link_trace(&mut event, &trace_id, &span_id);
    }
    event.request = None;
    event.user = None;
    event.breadcrumbs = Vec::new().into();
    event.message = event.message.map(|m| redact::text(&m).into_owned());
    if let Some(entry) = event.logentry.as_mut() {
        entry.message = redact::text(&entry.message).into_owned();
    }
    for exception in &mut event.exception.values {
        exception.value = exception
            .value
            .take()
            .map(|v| redact::text(&v).into_owned());
    }
    for (name, value) in &mut event.tags {
        *value = redact::field(name, value).into_owned();
    }
    for (name, value) in &mut event.extra {
        scrub_value(name, value);
    }
    for context in event.contexts.values_mut() {
        if let Context::Other(fields) = context {
            for (name, value) in fields {
                scrub_value(name, value);
            }
        }
    }
    event
}

/// The trace ID as a tag (searchable, and the same text as the log line's `trace_id`) and as
/// the event's trace context.
fn link_trace(event: &mut Event<'static>, trace_id: &str, span_id: &str) {
    event.tags.insert("trace_id".into(), trace_id.into());
    event.tags.insert("span_id".into(), span_id.into());
    let (Some(trace), Some(span)) = (hex_bytes::<16>(trace_id), hex_bytes::<8>(span_id)) else {
        return;
    };
    let context = TraceContext {
        trace_id: trace.into(),
        span_id: span.into(),
        ..TraceContext::default()
    };
    event
        .contexts
        .insert("trace".into(), Context::Trace(Box::new(context)));
}

fn hex_bytes<const N: usize>(hex: &str) -> Option<[u8; N]> {
    let mut out = [0u8; N];
    if hex.len() != N * 2 {
        return None;
    }
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(hex.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

fn scrub_value(name: &str, value: &mut Value) {
    if redact::is_denied_name(name) {
        *value = Value::from(redact::REDACTED);
        return;
    }
    match value {
        Value::String(text) => *text = redact::text(text).into_owned(),
        Value::Object(fields) => {
            for (inner, value) in fields {
                scrub_value(inner, value);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|item| scrub_value(name, item)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use sentry::protocol::{Exception, Request};

    use super::*;

    #[test]
    fn events_lose_request_data_and_credentials() {
        let mut event = Event {
            message: Some("failed with Bearer abc.def".into()),
            request: Some(Request {
                data: Some("file bytes".into()),
                ..Request::default()
            }),
            ..Event::default()
        };
        event.exception.values.push(Exception {
            value: Some("token eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiJhbGljZSJ9.c2lnbmF0dXJl".into()),
            ..Exception::default()
        });
        event.tags.insert("password".into(), "hunter2".into());
        event.extra.insert("secret".into(), Value::from("s3cr3t"));
        let fields = serde_json::json!({ "authorization": "Basic x", "nested": { "dek": [1, 2] } });
        let serde_json::Value::Object(fields) = fields else {
            unreachable!()
        };
        event.contexts.insert(
            "Rust Tracing Fields".into(),
            Context::Other(fields.into_iter().collect()),
        );

        let sent = serde_json::to_string(&scrub(event)).unwrap();
        for leaked in [
            "file bytes",
            "abc.def",
            "eyJhbGci",
            "hunter2",
            "s3cr3t",
            "Basic x",
        ] {
            assert!(!sent.contains(leaked), "{leaked} in {sent}");
        }
        assert!(sent.contains("\"dek\":\"[redacted]\""), "{sent}");
    }

    #[test]
    fn hex_ids_parse_to_bytes() {
        assert_eq!(hex_bytes::<2>("0aff"), Some([0x0a, 0xff]));
        assert_eq!(hex_bytes::<2>("0af"), None);
        assert_eq!(hex_bytes::<2>("zzzz"), None);
    }
}
