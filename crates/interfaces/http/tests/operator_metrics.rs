//! `rustdrive_operator_requests_total{endpoint, outcome}` (tui-console K11.9). One test: the
//! recorder is process-wide.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{
    FakeAuthenticator, FakeClock, FakeIds, FakeOperatorCatalog, FakeWorld,
};
use rustdrive_application::operator::{AnswerCache, NodeInfo, OperatorServices};
use rustdrive_application::ports::Clock;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::InstallPermission;
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_operator};
use tower::ServiceExt;

#[tokio::test]
async fn operator_requests_are_counted_by_endpoint_and_outcome() {
    let recorder = rustdrive_http::metrics::install_recorder().unwrap();
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    let mut operator = world.admin_ctx("op");
    operator.install_permissions = BTreeSet::from([InstallPermission::OperatorRead]);
    auth.insert("operator", operator);
    auth.insert("tenant-admin", world.admin_ctx("root"));
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let services = OperatorServices {
        catalog: Arc::new(FakeOperatorCatalog::default()),
        directory: Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default()))),
        shards: Vec::new(),
        shard_timeout: Duration::from_secs(5),
        probe_timeout: Duration::from_secs(1),
        node: NodeInfo {
            version: "test".into(),
            roles: Vec::new(),
            started_at: clock.now(),
        },
        clock,
        cache: AnswerCache::disabled(),
        limit: None,
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let app = router_with_operator(
        health,
        state,
        PageTokens::ephemeral(),
        Some(Arc::new(services)),
    );
    for (token, want) in [
        ("operator", StatusCode::OK),
        ("tenant-admin", StatusCode::FORBIDDEN),
    ] {
        let request = Request::get("/v1/operator/shards")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), want);
    }
    let text = recorder.render();
    for outcome in ["ok", "denied"] {
        let series = format!(
            "rustdrive_operator_requests_total{{endpoint=\"/v1/operator/shards\",outcome=\"{outcome}\"}} 1"
        );
        assert!(text.contains(&series), "{series} missing from:\n{text}");
    }
}
