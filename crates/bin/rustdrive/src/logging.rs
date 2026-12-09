//! Process-wide structured logging: one JSON object per line by default (phase 7, S13).
//!
//! A JSON line holds `timestamp`, `level`, `target`, `role` and `node`, the fields of every
//! enclosing span (`request_id`, `tenant_id`, ...), the event's own fields and `message`, and
//! the OpenTelemetry `trace_id` and `span_id` when a trace is active. `role` is the process's
//! role list unless an enclosing `role` span names the one role at work; no field overwrites
//! `timestamp`, `level`, `target`, `node`, `trace_id` or `span_id`. Every field passes the
//! redaction deny list ([`crate::telemetry::redact`]) in both formats.

use std::fmt;

use serde_json::{Map, Value};
use tracing::field::{Field, Visit};
use tracing::subscriber::Interest;
use tracing::{Event, Level, Metadata, Subscriber, span};
use tracing_subscriber::field::{MakeExt, RecordFields};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::format::{Writer, debug_fn};
use tracing_subscriber::fmt::time::{FormatTime, SystemTime};
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, FormattedFields, MakeWriter};
use tracing_subscriber::layer::{Context, Filter};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};

use crate::config::{LogConfig, LogFormat};
use crate::telemetry::{Identity, otel, redact};

/// The log layer writing to `writer` (stderr in production). `RUST_LOG` overrides `log.level`
/// when set.
pub fn layer<S, W>(
    config: &LogConfig,
    identity: &Identity,
    writer: W,
) -> Box<dyn Layer<S> + Send + Sync>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: for<'w> MakeWriter<'w> + Send + Sync + 'static,
{
    let rust_log = std::env::var(EnvFilter::DEFAULT_ENV).ok();
    let filter = effective_filter(rust_log.as_deref(), &config.level);
    let fmt = tracing_subscriber::fmt::layer().with_writer(writer);
    match config.format {
        LogFormat::Json => fmt
            .fmt_fields(JsonFields)
            .event_format(JsonLines(identity.clone()))
            .with_filter(filter)
            .boxed(),
        LogFormat::Pretty => fmt
            .fmt_fields(debug_fn(pretty_field).delimited(" "))
            .with_filter(filter)
            .boxed(),
    }
}

/// One redacted field of the `pretty` format.
fn pretty_field(writer: &mut Writer<'_>, field: &Field, value: &dyn fmt::Debug) -> fmt::Result {
    let text = format!("{value:?}");
    let clean = redact::field(field.name(), &text);
    if field.name() == "message" {
        write!(writer, "{clean}")
    } else {
        write!(writer, "{}={clean}", field.name())
    }
}

/// Collects fields into a JSON object, through the redaction deny list.
struct JsonVisitor<'a>(&'a mut Map<String, Value>);

impl JsonVisitor<'_> {
    fn text(&mut self, field: &Field, text: &str) {
        let clean = redact::field(field.name(), text).into_owned();
        self.0.insert(field.name().to_owned(), Value::String(clean));
    }

    fn value(&mut self, field: &Field, value: Value) {
        let value = if redact::is_denied_name(field.name()) {
            Value::from(redact::REDACTED)
        } else {
            value
        };
        self.0.insert(field.name().to_owned(), value);
    }
}

impl Visit for JsonVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.text(field, value);
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.text(field, &format!("{value:?}"));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.value(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.value(field, Value::from(value));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.value(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.value(field, Value::from(value));
    }
}

fn record_into(map: &mut Map<String, Value>, fields: impl RecordFields) {
    fields.record(&mut JsonVisitor(map));
}

/// Span fields, stored as a JSON object per span; a later `record` merges into it.
struct JsonFields;

impl<'w> FormatFields<'w> for JsonFields {
    fn format_fields<R: RecordFields>(&self, mut writer: Writer<'w>, fields: R) -> fmt::Result {
        let mut map = Map::new();
        record_into(&mut map, fields);
        write!(writer, "{}", Value::Object(map))
    }

    fn add_fields(
        &self,
        current: &'w mut FormattedFields<Self>,
        fields: &span::Record<'_>,
    ) -> fmt::Result {
        let mut map = match serde_json::from_str(&current.fields) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        };
        record_into(&mut map, fields);
        current.fields = Value::Object(map).to_string();
        Ok(())
    }
}

/// The JSON line of an event (see the module docs).
struct JsonLines(Identity);

impl<S> FormatEvent<S, JsonFields> for JsonLines
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn format_event(
        &self,
        ctx: &FmtContext<'_, S, JsonFields>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let meta = event.metadata();
        let mut line = Map::new();
        // A `role` span field (each role's task runs in one) narrows the process's role list.
        line.insert("role".into(), Value::from(self.0.service.as_str()));
        span_fields(ctx, &mut line);
        record_into(&mut line, event);
        // The line's identity: no span or event field may overwrite it.
        line.insert("timestamp".into(), Value::String(timestamp()));
        line.insert("level".into(), Value::from(meta.level().as_str()));
        line.insert("target".into(), Value::from(meta.target()));
        line.insert("node".into(), Value::from(self.0.node.as_str()));
        if let Some((trace_id, span_id)) = otel::current_ids() {
            line.insert("trace_id".into(), Value::String(trace_id));
            line.insert("span_id".into(), Value::String(span_id));
        }
        writeln!(writer, "{}", Value::Object(line))
    }
}

/// The fields of the event's spans, outermost first (an inner span's field wins), and the
/// innermost span's name as `span`.
fn span_fields<S>(ctx: &FmtContext<'_, S, JsonFields>, line: &mut Map<String, Value>)
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    let Some(scope) = ctx.event_scope() else {
        return;
    };
    for span in scope.from_root() {
        let extensions = span.extensions();
        let fields = extensions.get::<FormattedFields<JsonFields>>();
        if let Some(Ok(Value::Object(map))) = fields.map(|f| serde_json::from_str(&f.fields)) {
            line.extend(map);
        }
        line.insert("span".into(), Value::from(span.name()));
    }
}

fn timestamp() -> String {
    let mut text = String::new();
    let _ = SystemTime.format_time(&mut Writer::new(&mut text));
    text
}

/// The filter every event passes: `RUST_LOG` (or `log.level`), with rmcp
/// capped at `info` whatever that filter says.
fn effective_filter(rust_log: Option<&str>, level: &str) -> RmcpCapped {
    RmcpCapped(base_filter(rust_log, level))
}

fn base_filter(rust_log: Option<&str>, level: &str) -> EnvFilter {
    rust_log
        .and_then(|directives| EnvFilter::try_new(directives).ok())
        .or_else(|| EnvFilter::try_new(level).ok())
        .unwrap_or_else(|| EnvFilter::new("info"))
}

/// An [`EnvFilter`] that never enables rmcp's `debug` and `trace` events: rmcp logs every MCP
/// request and response at `debug`, and MCP tool arguments and results carry secrets
/// (share-link passwords, link and file-request tokens). Everything else is the inner filter's
/// answer, and the cap is decided per callsite, so it costs nothing per event.
struct RmcpCapped(EnvFilter);

fn below_rmcp_debug(meta: &Metadata<'_>) -> bool {
    let rmcp = meta.target() == "rmcp" || meta.target().starts_with("rmcp::");
    !rmcp || *meta.level() <= Level::INFO
}

impl<S> Filter<S> for RmcpCapped {
    fn enabled(&self, meta: &Metadata<'_>, ctx: &Context<'_, S>) -> bool {
        below_rmcp_debug(meta) && Filter::<S>::enabled(&self.0, meta, ctx)
    }

    fn callsite_enabled(&self, meta: &'static Metadata<'static>) -> Interest {
        if below_rmcp_debug(meta) {
            Filter::<S>::callsite_enabled(&self.0, meta)
        } else {
            Interest::never()
        }
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Filter::<S>::max_level_hint(&self.0)
    }

    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        Filter::<S>::on_new_span(&self.0, attrs, id, ctx);
    }

    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        Filter::<S>::on_record(&self.0, id, values, ctx);
    }

    fn on_enter(&self, id: &span::Id, ctx: Context<'_, S>) {
        Filter::<S>::on_enter(&self.0, id, ctx);
    }

    fn on_exit(&self, id: &span::Id, ctx: Context<'_, S>) {
        Filter::<S>::on_exit(&self.0, id, ctx);
    }

    fn on_close(&self, id: span::Id, ctx: Context<'_, S>) {
        Filter::<S>::on_close(&self.0, id, ctx);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Buffer {
        type Writer = Buffer;

        fn make_writer(&'a self) -> Buffer {
            self.clone()
        }
    }

    fn logged_under(rust_log: Option<&str>, level: &str) -> String {
        let buffer = Buffer::default();
        let layer = tracing_subscriber::fmt::layer()
            .with_writer(buffer.clone())
            .with_filter(effective_filter(rust_log, level));
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            emit_rmcp_secrets();
            emit_rmcp_info();
            emit_others();
        });
        String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
    }

    // One function per pair of events: each tracing macro counts heavily in clippy's
    // cognitive complexity.
    fn emit_rmcp_secrets() {
        tracing::debug!(target: "rmcp::service", "request password=hunter2");
        tracing::trace!(target: "rmcp", "response token=abc");
    }

    fn emit_rmcp_info() {
        tracing::info!(target: "rmcp::service", "rmcp lifecycle");
    }

    fn emit_others() {
        tracing::debug!(target: "rustdrive_mcp", "own debug");
        tracing::debug!(target: "rmcpish", "other crate debug");
    }

    #[test]
    fn rust_log_debug_keeps_rmcp_debug_events_out() {
        let logged = logged_under(Some("debug"), "info");
        assert!(!logged.contains("hunter2"), "{logged}");
        assert!(logged.contains("rmcp lifecycle"), "{logged}");
        assert!(logged.contains("own debug"), "{logged}");
        assert!(logged.contains("other crate debug"), "{logged}");
    }

    #[test]
    fn an_explicit_rmcp_trace_directive_is_capped_too() {
        let logged = logged_under(Some("info,rmcp=trace,rmcp::service=trace"), "info");
        assert!(!logged.contains("hunter2"), "{logged}");
        assert!(!logged.contains("token=abc"), "{logged}");
        assert!(logged.contains("rmcp lifecycle"), "{logged}");
    }

    #[test]
    fn log_level_applies_without_rust_log() {
        let logged = logged_under(None, "trace");
        assert!(!logged.contains("hunter2"), "{logged}");
        assert!(logged.contains("own debug"), "{logged}");
    }

    #[test]
    fn the_default_level_keeps_info_and_drops_debug() {
        let logged = logged_under(None, "info");
        assert!(logged.contains("rmcp lifecycle"), "{logged}");
        assert!(!logged.contains("own debug"), "{logged}");
    }

    #[test]
    fn an_invalid_rust_log_falls_back_to_log_level() {
        let logged = logged_under(Some("=[bad"), "warn");
        assert!(!logged.contains("rmcp lifecycle"), "{logged}");
        assert!(!logged.contains("own debug"), "{logged}");
    }

    fn logged_as(format: LogFormat) -> String {
        let buffer = Buffer::default();
        let config = LogConfig {
            format,
            level: "info".into(),
        };
        let identity = Identity {
            service: "api,worker".into(),
            node: "node-1".into(),
        };
        let subscriber =
            tracing_subscriber::registry().with(layer(&config, &identity, buffer.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info_span!("role", role = "api").in_scope(emit_in_a_request);
        });
        String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap()
    }

    fn emit_in_a_request() {
        let span = tracing::info_span!(
            "request",
            request_id = "r-1",
            node = "spoofed",
            level = "spoofed",
            tenant_id = tracing::field::Empty
        );
        let _entered = span.enter();
        span.record("tenant_id", "t-1");
        tracing::info!(
            authorization = "Basic dXNlcjpwYXNz",
            detail = "sent Bearer abc.def",
            size = 3,
            "uploaded"
        );
    }

    #[test]
    fn json_lines_carry_identity_and_span_fields_and_never_a_credential() {
        let logged = logged_as(LogFormat::Json);
        let line: Value = serde_json::from_str(logged.trim()).unwrap();
        assert_eq!(line["role"], "api", "the role span narrows the role list");
        assert_eq!(
            line["node"], "node-1",
            "a span field cannot overwrite the node"
        );
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["request_id"], "r-1");
        assert_eq!(line["tenant_id"], "t-1", "a recorded field is merged");
        assert_eq!(line["span"], "request");
        assert_eq!(line["message"], "uploaded");
        assert_eq!(line["size"], 3);
        assert_eq!(line["authorization"], redact::REDACTED);
        assert_eq!(line["detail"], "sent Bearer [redacted]");
        assert!(line.get("trace_id").is_none(), "no trace without the layer");
    }

    #[test]
    fn the_pretty_format_redacts_too() {
        let logged = logged_as(LogFormat::Pretty);
        assert!(logged.contains("uploaded"), "{logged}");
        assert!(!logged.contains("dXNlcjpwYXNz"), "{logged}");
        assert!(!logged.contains("abc.def"), "{logged}");
    }
}
