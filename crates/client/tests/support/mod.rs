//! Shared by the client's integration tests that run against the real `/v1` router: serving it
//! in process and reading the committed OpenAPI document.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use rustdrive_application::Services;
use rustdrive_application::auth::RequestAuthenticator;
use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{
    FakeAuthenticator, FakeClock, FakeEgress, FakeEventBus, FakeIds, FakeOperatorCatalog,
};
use rustdrive_application::operator::{AnswerCache, NodeInfo, OperatorServices};
use rustdrive_application::ports::Clock;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_http::watch::{WatchHub, WatchSettings};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_operator};

/// Serves the api router over `services`, with `auth`'s tokens and a watch hub, on a loopback
/// port; returns its base URL.
pub async fn serve(services: Services, auth: FakeAuthenticator) -> String {
    let tenants = Arc::new(TenantRouter::single(services));
    serve_app(app(tenants, Arc::new(auth))).await
}

/// The api router over `tenants` (one shard or several), with `auth`'s tokens, a watch hub and
/// the operator API on (over an empty catalog), so every documented operation reaches a route.
pub fn app(tenants: Arc<TenantRouter>, auth: Arc<dyn RequestAuthenticator>) -> axum::Router {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth,
        router: tenants,
    };
    // The change stream needs the api role's watch hub (phase 5, decision C4).
    let hub = WatchHub::new(Arc::new(FakeEventBus::default()), WatchSettings::default());
    let routes = router_with_operator(
        health,
        state,
        PageTokens::ephemeral(),
        Some(operator_services()),
    );
    let app = rustdrive_http::watch::layer(routes, hub);
    // Targets (webhooks, remote pinning) are checked by a scripted egress guard that blocks
    // nothing, so a request that passes authorization is answered rather than 503.
    rustdrive_http::egress::layer(app, Arc::new(FakeEgress::default()))
}

/// Operator services over an empty catalog and no shards: no test token holds
/// `drive.operator.read`, so every operator call stops at authorization.
fn operator_services() -> Arc<OperatorServices> {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    Arc::new(OperatorServices {
        catalog: Arc::new(FakeOperatorCatalog::default()),
        directory: Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default()))),
        shards: Vec::new(),
        shard_timeout: Duration::from_secs(5),
        probe_timeout: Duration::from_secs(1),
        node: NodeInfo {
            version: "test".into(),
            roles: vec!["api".into()],
            started_at: clock.now(),
        },
        clock,
        cache: AnswerCache::disabled(),
        limit: None,
    })
}

/// Serves `app` on a loopback port; returns its base URL.
pub async fn serve_app(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Every operation ID of the committed OpenAPI document.
pub fn documented_operations() -> BTreeSet<String> {
    operation_ids(|_| true)
}

/// The operation IDs of the committed OpenAPI document that need no token: no `security`, or
/// an empty requirement among its alternatives (an optional token, as on `/v1/r`).
#[allow(
    dead_code,
    reason = "not every test binary that includes this module uses it"
)]
pub fn public_operations() -> BTreeSet<String> {
    operation_ids(|op| {
        op.get("security")
            .and_then(serde_json::Value::as_array)
            .is_none_or(|alternatives| {
                alternatives
                    .iter()
                    .any(|r| r.as_object().is_some_and(serde_json::Map::is_empty))
            })
    })
}

fn operation_ids(keep: impl Fn(&serde_json::Value) -> bool) -> BTreeSet<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../openapi/rustdrive.json");
    let doc: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    doc["paths"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|item| item.as_object().unwrap().values())
        .filter(|op| keep(op))
        .map(|op| op["operationId"].as_str().unwrap().to_owned())
        .collect()
}
