//! The change stream's shared state (`GET /v1/changes/watch`, decisions C3 and C4 of phase 5).
//!
//! The api role builds one [`WatchHub`] over its event bus and installs it with [`layer`];
//! W2-SSE's handler reads it as a request extension. It is not part of [`crate::AppState`],
//! so the router tests that never stream need not build one.

use axum::{Extension, Router};
pub use rustdrive_application::usecases::changes::watch::{WatchHub, WatchSettings};

/// Makes `hub` available to the watch handler.
pub fn layer(router: Router, hub: WatchHub) -> Router {
    router.layer(Extension(hub))
}
