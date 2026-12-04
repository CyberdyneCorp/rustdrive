//! REST interface of the `api` role.
//!
//! Health and readiness, the `/v1` drive API (contract-first: every phase-1 endpoint exists and
//! answers 501 until its stream lands), `/openapi.json`, and the metrics endpoint served on a
//! separate listener. Every route gets the same middleware: request IDs, sensitive-header
//! redaction and request tracing. Every error is problem+json with a stable `code`.

pub mod auth;
mod error;
mod extract;
mod health;
pub mod metrics;
mod middleware;
mod openapi;
mod problem;
mod routes;
mod state;

use std::future::Future;
use std::sync::Arc;

use axum::Router;
use axum::http::header;
use axum::routing::get;
use tokio::net::TcpListener;

pub use error::{ApiError, ApiResult};
pub use middleware::REQUEST_ID_HEADER;
pub use openapi::{openapi, openapi_json};
pub use state::{ApiState, AppState};

/// The api role's router, with middleware applied.
pub fn router(health: ApiState, app: AppState) -> Router {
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
        .merge(api.with_state(app))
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
