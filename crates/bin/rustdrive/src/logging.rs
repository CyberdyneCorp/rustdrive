//! Process-wide structured logging: one JSON object per line by default.

use tracing::subscriber::Interest;
use tracing::{Level, Metadata, span};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, Filter, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, Registry};

use crate::config::{LogConfig, LogFormat};

/// Installs the global subscriber. `RUST_LOG` overrides `log.level` when set.
pub fn init(config: &LogConfig) {
    let fmt = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    let layer: Box<dyn Layer<Registry> + Send + Sync> = match config.format {
        LogFormat::Json => fmt
            .json()
            .with_current_span(true)
            .with_span_list(true)
            .flatten_event(true)
            .boxed(),
        LogFormat::Pretty => fmt.boxed(),
    };
    let rust_log = std::env::var(EnvFilter::DEFAULT_ENV).ok();
    let filter = effective_filter(rust_log.as_deref(), &config.level);
    // A second init (tests) keeps the first subscriber.
    let _ = tracing_subscriber::registry()
        .with(layer.with_filter(filter))
        .try_init();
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

    use tracing_subscriber::fmt::MakeWriter;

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
}
