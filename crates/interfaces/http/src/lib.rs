//! REST interface of the `api` role.
//!
//! Health and readiness, the `/v1` drive API, `/openapi.json`, and the metrics endpoint served
//! on a separate listener; optional CORS for a web app on another origin (`cors`). Every route gets the same middleware: request IDs, sensitive-header
//! redaction and request tracing. Every error is problem+json with a stable `code`.

pub mod auth;
pub mod client_ip;
pub mod consistency;
pub mod conventions;
pub mod cors;
pub mod egress;
mod error;
mod extract;
mod health;
pub mod metrics;
pub mod metrics_layer;
mod middleware;
mod openapi;
mod problem;
pub mod publishing;
pub mod range;
mod routes;
mod state;
mod trace;
pub mod watch;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::http::header;
use axum::routing::get;
use tokio::net::TcpListener;

pub use conventions::PageTokens;
pub use error::{ApiError, ApiResult};
pub use health::{READY, check_all as check_readiness};
pub use metrics_exporter_prometheus::PrometheusHandle;
pub use middleware::REQUEST_ID_HEADER;
pub use openapi::{openapi, openapi_json};
pub use state::{ApiState, AppState};
pub use trace::TRACEPARENT_HEADER;

/// The api role's router, with middleware applied. Page tokens are signed with a random
/// per-process key, so they do not verify on other nodes or after a restart: for tests and
/// single-node development. Production uses [`router_with_page_tokens`].
pub fn router(health: ApiState, app: AppState) -> Router {
    router_with_page_tokens(health, app, PageTokens::ephemeral())
}

/// The api role's router, signing page tokens with `page_tokens` (built from
/// `api.signing_key`, shared by every api node).
pub fn router_with_page_tokens(health: ApiState, app: AppState, page_tokens: PageTokens) -> Router {
    router_with_operator(health, app, page_tokens, None)
}

/// [`router_with_page_tokens`], with `/v1/operator/*` served by `operator` when given
/// (`operator.enabled`, tui-console K11.5). Without it those paths answer 404 like any unknown
/// path. The operator services are a layer of the operator routes alone: no tenant route can
/// reach them.
pub fn router_with_operator(
    health: ApiState,
    app: AppState,
    page_tokens: PageTokens,
    operator: Option<Arc<rustdrive_application::operator::OperatorServices>>,
) -> Router {
    let (mut api, _) = routes::api().split_for_parts();
    if let Some(services) = operator {
        let (operator_routes, _) = routes::operator().split_for_parts();
        api = api.merge(
            operator_routes
                .layer(axum::middleware::from_fn(auth::operator::observe))
                .layer(axum::Extension(services)),
        );
    }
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

/// `/healthz` and `/readyz` alone, for the listeners of other roles (the mcp role, phase 4b).
pub fn health_router(health: ApiState) -> Router {
    health::routes(health)
}

/// The observability listener of every role (decision S10 of phase 7): `/metrics` with
/// `/healthz` and `/readyz` over the probes of every role the process runs.
pub fn observability_router(metrics: PrometheusHandle, health: ApiState) -> Router {
    health::describe();
    metrics::router(metrics).merge(health::routes(health))
}

/// The scopes REST routes ask for: `rustdrive:share` is an MCP-only scope (phase 4b C4).
pub const REST_SCOPES: [rustdrive_domain::Scope; 3] = [
    rustdrive_domain::Scope::Read,
    rustdrive_domain::Scope::Write,
    rustdrive_domain::Scope::Admin,
];

/// The api role's protected-resource document (RFC 9728) at
/// `/.well-known/oauth-protected-resource`, from which `rustdrive login --server` learns the
/// issuer and the CLI's client ID (phase 4b C10). `resource` is the api's public URL; the
/// [`REST_SCOPES`] are listed. Merged into the api router by the binary.
pub fn protected_resource_router(
    resource: &str,
    issuer: &str,
    cli_client_id: Option<String>,
) -> Router {
    use rustdrive_api_types::oauth::ProtectedResourceMetadata;
    let scopes = REST_SCOPES.map(rustdrive_domain::Scope::as_str);
    let mut document = ProtectedResourceMetadata::new(resource, issuer, &scopes);
    document.resource_name = Some("Rustdrive API".to_owned());
    document.rustdrive_cli_client_id = cli_client_id;
    let document = Arc::new(document);
    middleware::apply(Router::new().route(
        rustdrive_api_types::oauth::PROTECTED_RESOURCE_PATH,
        get(move || {
            let document = document.clone();
            async move { axum::Json((*document).clone()) }
        }),
    ))
}

/// The middleware every api route gets (request IDs, sensitive-header redaction, request
/// tracing), for routers built elsewhere, such as the mcp role's.
pub fn with_middleware(router: Router) -> Router {
    middleware::apply(router)
}

/// Serves `app` on `listener` until `stop` resolves, then lets in-flight requests finish.
/// Every request carries its peer address (`ConnectInfo<SocketAddr>`), which
/// [`client_ip::layer`] and the public-route rate limits rely on.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    stop: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(stop)
    .await
}
