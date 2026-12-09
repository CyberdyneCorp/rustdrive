//! Phase 7 (S13): a run's `Run` frame carries the trace context of the caller's `hook.run`
//! span, so the hooks role joins the caller's trace. Its own test binary: the propagator is
//! process-wide.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rustdrive_application::ports::HookRunner;
use rustdrive_application::trace_context::{self, TracePropagator};
use rustdrive_domain::{HookTrigger, RunOutcome};
use rustdrive_hooks_protocol::{CallerMessage, WireOutcome, WireReport, WorkerMessage};
use support::{Host, Wasm, client, hello, run, scripted, send};

/// Names the current span instead of a real trace context: enough to show which span the
/// frame was built in.
struct SpanName;

impl TracePropagator for SpanName {
    fn current(&self) -> Option<String> {
        tracing::Span::current()
            .metadata()
            .map(|meta| format!("span:{}", meta.name()))
    }

    fn set_parent(&self, _span: &tracing::Span, _traceparent: &str) {}
}

#[tokio::test]
async fn the_run_frame_carries_the_hook_run_span_context() {
    trace_context::install(Box::new(SpanName));
    let _default = tracing::subscriber::set_default(tracing_subscriber::registry());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let (addr, server) = scripted(move |mut conn| {
        let recorded = recorded.clone();
        async move {
            let CallerMessage::Run { traceparent, .. } = hello(&mut conn).await else {
                panic!("expected a run");
            };
            recorded.lock().unwrap().push(traceparent);
            let report = WireReport::ended(WireOutcome::Completed);
            send(&mut conn, WorkerMessage::Done { report }).await;
        }
    })
    .await;
    let source = Arc::new(Wasm {
        bytes: Bytes::from_static(b"wasm"),
        ..Wasm::default()
    });
    let host = Host {
        data: Bytes::from_static(b"hello"),
        doc: None,
    };

    let job = tracing::info_span!("job");
    let hooks = client(addr, Arc::default());
    let running = hooks.run(
        run(HookTrigger::PostCommit, source, Duration::from_secs(1)),
        &host,
    );
    let report = tracing::Instrument::instrument(running, job).await.unwrap();

    server.abort();
    assert_eq!(report.outcome, RunOutcome::Completed);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen, [Some("span:hook.run".to_owned())]);
}
