//! W3C trace context across roles (phase 7, decision S13).
//!
//! A trace crosses roles three ways: the `traceparent` header of a request from a trusted
//! proxy, the `jobs.traceparent` column (filled when a job is enqueued, continued when a worker
//! runs it), and the optional `traceparent` of the hooks protocol's `Run` frame. Outbound
//! webhooks carry none.
//!
//! This crate knows no OpenTelemetry: the binary installs a [`TracePropagator`] at start-up.
//! Until it does (tests, tools), [`current`] is `None` and [`set_parent`] does nothing, so
//! enqueued jobs carry no trace context and jobs run in traces of their own.

use std::sync::OnceLock;

/// Reads and continues W3C trace context.
pub trait TracePropagator: Send + Sync + 'static {
    /// The `traceparent` of the current span; `None` outside a trace.
    fn current(&self) -> Option<String>;

    /// Makes the remote span `traceparent` names the parent of `span`. A malformed value is
    /// ignored: `span` then starts a trace of its own.
    fn set_parent(&self, span: &tracing::Span, traceparent: &str);
}

static PROPAGATOR: OnceLock<Box<dyn TracePropagator>> = OnceLock::new();

/// Installs the process's propagator; `false` (and nothing changes) when one already is.
pub fn install(propagator: Box<dyn TracePropagator>) -> bool {
    PROPAGATOR.set(propagator).is_ok()
}

/// The `traceparent` of the current span, if a propagator is installed and a trace is active.
pub fn current() -> Option<String> {
    PROPAGATOR.get().and_then(|p| p.current())
}

/// [`current`] when it has the `traceparent` shape: what a job queue stores.
pub fn current_valid() -> Option<String> {
    current().filter(|t| is_traceparent(t))
}

/// Continues the trace `traceparent` names in `span`; nothing without either.
pub fn set_parent(span: &tracing::Span, traceparent: Option<&str>) {
    if let (Some(propagator), Some(traceparent)) = (PROPAGATOR.get(), traceparent) {
        propagator.set_parent(span, traceparent);
    }
}

/// Whether `value` has the W3C `traceparent` shape: `vv-<32 hex>-<16 hex>-ff`, lowercase (the
/// `jobs.traceparent` column's `CHECK`).
pub fn is_traceparent(value: &str) -> bool {
    let lower_hex = |part: &str, len: usize| {
        part.len() == len && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let parts: Vec<&str> = value.split('-').collect();
    matches!(parts.as_slice(), [version, trace, span, flags]
        if lower_hex(version, 2) && lower_hex(trace, 32) && lower_hex(span, 16) && lower_hex(flags, 2))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

    #[test]
    fn traceparents_are_recognized_by_shape() {
        assert!(is_traceparent(SAMPLE));
        for bad in [
            "",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331",
            "00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b716920333-01",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-ff",
            "zz-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        ] {
            assert!(!is_traceparent(bad), "{bad}");
        }
    }

    #[test]
    fn without_a_propagator_there_is_no_context_and_parents_are_ignored() {
        // This crate's tests never install one.
        assert_eq!(current(), None);
        set_parent(&tracing::Span::none(), Some(SAMPLE));
    }
}
