//! The change stream's shared state (`GET /v1/changes/watch`, decisions C3 and C4 of phase 5).
//!
//! The api role builds one [`WatchHub`] over its event bus and installs it with [`layer`];
//! W2-SSE's handler reads it as a request extension. It is not part of [`crate::AppState`],
//! so the router tests that never stream need not build one.

use axum::{Extension, Router};
use futures::{Stream, StreamExt as _};
pub use rustdrive_application::usecases::changes::watch::{WatchHub, WatchSettings};

use crate::metrics::SSE_STREAMS;

/// Makes `hub` available to the watch handler, and exposes `rustdrive_sse_streams` at 0.
pub fn layer(router: Router, hub: WatchHub) -> Router {
    metrics::gauge!(SSE_STREAMS).set(0.0);
    router.layer(Extension(hub))
}

/// One open stream in `rustdrive_sse_streams` (phase 7, S12), until it is dropped: the client
/// went away, the stream ended, or the node shut it down.
#[derive(Debug)]
struct OpenStream;

impl OpenStream {
    fn open() -> Self {
        metrics::gauge!(SSE_STREAMS).increment(1.0);
        Self
    }
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        metrics::gauge!(SSE_STREAMS).decrement(1.0);
    }
}

/// `stream`, counted in `rustdrive_sse_streams` while it lives.
pub(crate) fn counted<S: Stream>(stream: S) -> impl Stream<Item = S::Item> {
    let open = OpenStream::open();
    stream.map(move |item| {
        let _open = &open;
        item
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics_exporter_prometheus::PrometheusBuilder;

    #[tokio::test]
    async fn a_stream_counts_until_it_is_dropped() {
        let recorder = PrometheusBuilder::new().build_recorder();
        let handle = recorder.handle();
        let _guard = metrics::set_default_local_recorder(&recorder);
        let gauge = || {
            let text = handle.render();
            let line = text
                .lines()
                .find(|l| l.starts_with("rustdrive_sse_streams "));
            line.map(str::to_owned)
        };
        let a = counted(futures::stream::iter([1, 2]));
        let b = counted(futures::stream::pending::<u8>());
        assert_eq!(gauge().as_deref(), Some("rustdrive_sse_streams 2"));
        let items: Vec<_> = a.collect().await;
        assert_eq!(items, [1, 2]);
        assert_eq!(
            gauge().as_deref(),
            Some("rustdrive_sse_streams 1"),
            "collected and dropped"
        );
        drop(b);
        assert_eq!(gauge().as_deref(), Some("rustdrive_sse_streams 0"));
    }
}
