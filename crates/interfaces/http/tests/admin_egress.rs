//! The tenant egress allowlist over HTTP (`/v1/admin/egress-allowlist`, task 2.2, decision C6
//! of phase 5), over the in-memory fakes: admins read and replace it (`null` every public host,
//! `[]` none), each `PUT` is audited, invalid entries are 400 and change nothing, members are
//! 403 `forbidden` and tokens without `rustdrive:admin` 403 `insufficient_scope`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::RequestContext;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::{EventKind, Scope};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
const MEMBER: &str = "member-token";
const NO_ADMIN_SCOPE: &str = "admin-without-scope";
const PATH: &str = "/v1/admin/egress-allowlist";

struct Api {
    world: FakeWorld,
    app: axum::Router,
}

fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    auth.insert(
        MEMBER,
        RequestContext {
            scopes: Scope::ALL.into_iter().collect(),
            ..world.ctx("alice")
        },
    );
    auth.insert(
        NO_ADMIN_SCOPE,
        RequestContext {
            scopes: [Scope::Read, Scope::Write].into_iter().collect(),
            ..world.admin_ctx("root")
        },
    );
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    Api {
        app: router(health, state),
        world,
    }
}

impl Api {
    async fn call(&self, method: Method, bearer: &str, body: Option<Value>) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(PATH)
            .header("authorization", format!("Bearer {bearer}"));
        let req = match body {
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, bearer: &str) -> (StatusCode, Value) {
        self.call(Method::GET, bearer, None).await
    }

    async fn put(&self, bearer: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::PUT, bearer, Some(body)).await
    }
}

#[tokio::test]
async fn an_admin_reads_and_replaces_the_allowlist() {
    let api = api();
    let (status, body) = api.get(ADMIN).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"hosts": null})));

    let list = json!({"hosts": ["Hooks.Example.com.", "*.example.org"]});
    let (status, body) = api.put(ADMIN, list).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let normalized = json!({"hosts": ["hooks.example.com", "*.example.org"]});
    assert_eq!(body, normalized);
    assert_eq!(api.get(ADMIN).await.1, normalized);

    let (status, body) = api.put(ADMIN, json!({"hosts": []})).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"hosts": []})));
    let (status, body) = api.put(ADMIN, json!({"hosts": null})).await;
    assert_eq!((status, body), (StatusCode::OK, json!({"hosts": null})));
}

#[tokio::test]
async fn every_put_is_audited() {
    let api = api();
    let list = json!({"hosts": ["hooks.example.com"]});
    assert_eq!(api.put(ADMIN, list).await.0, StatusCode::OK);
    assert_eq!(
        api.put(ADMIN, json!({"hosts": null})).await.0,
        StatusCode::OK
    );
    let events = api
        .world
        .uow
        .events_of(EventKind::TenantEgressUpdated)
        .await;
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.audited));
    assert_eq!(
        events[0].payload["hosts"]["new"],
        json!(["hooks.example.com"])
    );
    assert_eq!(
        events[1].payload["hosts"]["old"],
        json!(["hooks.example.com"])
    );
    assert_eq!(events[1].payload["hosts"]["new"], Value::Null);
}

#[tokio::test]
async fn invalid_entries_are_400_and_change_nothing() {
    let api = api();
    for hosts in [
        json!(["10.0.0.0/8"]),
        json!(["https://hooks.example.com"]),
        json!(["user@hooks.example.com"]),
        json!(["[::1]"]),
        json!(["*"]),
        json!(vec!["a.example.com"; 201]),
    ] {
        let (status, body) = api.put(ADMIN, json!({ "hosts": hosts })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{hosts}: {body}");
        assert_eq!(body["code"], "invalid_request", "{hosts}");
    }
    let (status, _) = api.put(ADMIN, json!({"hosts": "a.example.com"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "not a list");
    assert_eq!(api.get(ADMIN).await.1, json!({"hosts": null}));
    let events = api
        .world
        .uow
        .events_of(EventKind::TenantEgressUpdated)
        .await;
    assert_eq!(events.len(), 0);
}

/// A missing or misspelled `hosts` is not read as `null` (every public host): it is 400 and
/// the stored list stays as it was.
#[tokio::test]
async fn a_missing_or_misspelled_hosts_field_is_400_and_changes_nothing() {
    let api = api();
    let narrow = json!({"hosts": ["hooks.example.com"]});
    assert_eq!(api.put(ADMIN, narrow.clone()).await.0, StatusCode::OK);
    for body in [
        json!({}),
        json!({"host": ["a.example.com"]}),
        json!({"hosts": ["a.example.com"], "extra": true}),
    ] {
        let (status, problem) = api.put(ADMIN, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {problem}");
    }
    assert_eq!(api.get(ADMIN).await.1, narrow);
    let events = api
        .world
        .uow
        .events_of(EventKind::TenantEgressUpdated)
        .await;
    assert_eq!(events.len(), 1, "only the first PUT is audited");
}

#[tokio::test]
async fn non_admins_are_403() {
    let api = api();
    let list = json!({"hosts": []});
    for (bearer, code) in [
        (MEMBER, "forbidden"),
        (NO_ADMIN_SCOPE, "insufficient_scope"),
    ] {
        let (status, body) = api.get(bearer).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::FORBIDDEN, &json!(code))
        );
        let (status, body) = api.put(bearer, list.clone()).await;
        assert_eq!(
            (status, &body["code"]),
            (StatusCode::FORBIDDEN, &json!(code))
        );
    }
    let denied = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denied.len(), 2, "the member's role denials are recorded");
    assert_eq!(
        api.get(ADMIN).await.1,
        json!({"hosts": null}),
        "nothing changed"
    );
}

#[tokio::test]
async fn the_allowlist_needs_authentication() {
    let api = api();
    let req = Request::builder().uri(PATH).body(Body::empty()).unwrap();
    let res = api.app.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}
