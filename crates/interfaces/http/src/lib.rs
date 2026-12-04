//! REST interface of the `api` role.
//!
//! Health and readiness, the `/v1` drive API (contract-first: every phase-1 endpoint exists and
//! answers 501 until its stream lands), `/openapi.json`, and the metrics endpoint served on a
//! separate listener. Every route gets the same middleware: request IDs, sensitive-header
//! redaction and request tracing. Every error is problem+json with a stable `code`.

pub mod auth;
pub mod conventions;
mod error;
mod extract;
mod health;
pub mod metrics;
mod middleware;
mod openapi;
mod problem;
pub mod range;
mod routes;
mod state;

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::http::header;
use axum::routing::get;
use tokio::net::TcpListener;

pub use conventions::PageTokens;
pub use error::{ApiError, ApiResult};
pub use middleware::REQUEST_ID_HEADER;
pub use openapi::{openapi, openapi_json};
pub use state::{ApiState, AppState};

/// The api role's router, with middleware applied. Page tokens are signed with a random
/// per-process key, so they do not verify on other nodes or after a restart: for tests and
/// single-node development. Production uses [`router_with_page_tokens`].
pub fn router(health: ApiState, app: AppState) -> Router {
    router_with_page_tokens(health, app, PageTokens::ephemeral())
}

/// The api role's router, signing page tokens with `page_tokens` (built from
/// `api.signing_key`, shared by every api node).
pub fn router_with_page_tokens(health: ApiState, app: AppState, page_tokens: PageTokens) -> Router {
    let (api, _) = routes::api().split_for_parts();
    let spec = Arc::new(openapi_json());
    let docs = Router::new().route(
        "/openapi.json",
        get(move || {
            let spec = spec.clone();
            async move {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    (*spec).clone(),
                )
            }
        }),
    );
    let routes = health::routes(health)
        .merge(docs)
        .merge(conventions::apply(api, &app, page_tokens).with_state(app))
        .fallback(problem::not_found)
        .method_not_allowed_fallback(problem::method_not_allowed);
    middleware::apply(routes)
}

/// Serves `app` on `listener` until `stop` resolves, then lets in-flight requests finish.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, app)
        .with_graceful_shutdown(stop)
        .await
}
