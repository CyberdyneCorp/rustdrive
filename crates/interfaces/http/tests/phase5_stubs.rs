//! The phase-5 REST contract (W1-CORE): the change stream, webhook, hook, binding and egress
//! routes authenticate first (401), check the scope (403 `insufficient_scope`) and the product
//! permission (403 `forbidden`), and answer 501 `not_implemented` until their wave-2 streams
//! land. Each stream replaces its rows with real tests.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::Scope;
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const MEMBER: &str = "member-token";
const READER: &str = "reader-token";
const ADMIN: &str = "admin-token";
const ID: &str = "00000000-0000-0000-0000-00000000beef";

fn app() -> axum::Router {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    let mut reader = world.ctx("bob");
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    auth.insert(ADMIN, world.admin_ctx("root"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        services: Arc::new(world.services.clone()),
    };
    router(health, state)
}

/// Who may call an operation once it is implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Needs {
    /// `rustdrive:read`.
    Read,
    /// `rustdrive:write` and `drive.webhooks.manage`.
    ManageWebhooks,
    /// `rustdrive:admin` and `drive.admin.hooks`.
    AdminHooks,
    /// `rustdrive:admin` (the admin role is checked by the use case).
    Admin,
}

struct Op {
    id: &'static str,
    method: Method,
    path: String,
    body: Option<Value>,
    needs: Needs,
}

fn op(id: &'static str, method: Method, path: &str, needs: Needs) -> Op {
    Op {
        id,
        method,
        path: path.replace("{id}", ID),
        body: None,
        needs,
    }
}

fn with_body(mut op: Op, body: Value) -> Op {
    op.body = Some(body);
    op
}

fn operations() -> Vec<Op> {
    let mut ops = webhook_operations();
    ops.extend(hook_operations());
    ops
}

/// The change stream, the webhooks and the egress allowlist.
fn webhook_operations() -> Vec<Op> {
    use Needs::{Admin, ManageWebhooks, Read};
    let webhook = json!({"targetUrl": "https://hooks.example.com/rd"});
    vec![
        op("watchChanges", Method::GET, "/v1/changes/watch", Read),
        op("listWebhooks", Method::GET, "/v1/webhooks", Read),
        with_body(
            op(
                "createWebhook",
                Method::POST,
                "/v1/webhooks",
                ManageWebhooks,
            ),
            webhook,
        ),
        op("getWebhook", Method::GET, "/v1/webhooks/{id}", Read),
        with_body(
            op(
                "updateWebhook",
                Method::PATCH,
                "/v1/webhooks/{id}",
                ManageWebhooks,
            ),
            json!({"active": false}),
        ),
        op(
            "deleteWebhook",
            Method::DELETE,
            "/v1/webhooks/{id}",
            ManageWebhooks,
        ),
        op(
            "listWebhookDeliveries",
            Method::GET,
            "/v1/webhooks/{id}/deliveries",
            Read,
        ),
        op(
            "replayWebhook",
            Method::POST,
            "/v1/webhooks/{id}/replay?from=c",
            ManageWebhooks,
        ),
        op(
            "getEgressAllowlist",
            Method::GET,
            "/v1/admin/egress-allowlist",
            Admin,
        ),
        with_body(
            op(
                "putEgressAllowlist",
                Method::PUT,
                "/v1/admin/egress-allowlist",
                Admin,
            ),
            json!({"hosts": null}),
        ),
    ]
}

/// The hook components and bindings.
fn hook_operations() -> Vec<Op> {
    use Needs::AdminHooks;
    let binding = json!({"componentId": ID, "trigger": "pre_commit"});
    vec![
        op(
            "uploadHookComponent",
            Method::POST,
            "/v1/hooks?name=exif_extractor",
            AdminHooks,
        ),
        op("listHookComponents", Method::GET, "/v1/hooks", AdminHooks),
        op(
            "getHookComponent",
            Method::GET,
            "/v1/hooks/{id}",
            AdminHooks,
        ),
        op(
            "testHookComponent",
            Method::POST,
            "/v1/hooks/{id}/test?name=a.pdf",
            AdminHooks,
        ),
        op(
            "listHookRuns",
            Method::GET,
            "/v1/hooks/{id}/runs",
            AdminHooks,
        ),
        op(
            "listHookBindings",
            Method::GET,
            "/v1/hook-bindings",
            AdminHooks,
        ),
        with_body(
            op(
                "createHookBinding",
                Method::POST,
                "/v1/hook-bindings",
                AdminHooks,
            ),
            binding,
        ),
        with_body(
            op(
                "updateHookBinding",
                Method::PATCH,
                "/v1/hook-bindings/{id}",
                AdminHooks,
            ),
            json!({"enabled": true}),
        ),
        op(
            "deleteHookBinding",
            Method::DELETE,
            "/v1/hook-bindings/{id}",
            AdminHooks,
        ),
    ]
}

async fn call(op: &Op, bearer: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(op.method.clone())
        .uri(op.path.as_str());
    if let Some(bearer) = bearer {
        builder = builder.header("authorization", format!("Bearer {bearer}"));
    }
    let req = match &op.body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string())),
        None => builder.body(Body::empty()),
    };
    let res = app().oneshot(req.unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[test]
fn the_table_covers_every_phase_five_operation() {
    let doc: Value =
        serde_json::from_str(include_str!("../../../../openapi/rustdrive.json")).unwrap();
    let documented: BTreeSet<&str> = doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(path, _)| {
            [
                "/v1/changes/watch",
                "/v1/webhooks",
                "/v1/hook",
                "/v1/admin/egress",
            ]
            .iter()
            .any(|prefix| path.starts_with(prefix))
        })
        .flat_map(|(_, item)| item.as_object().unwrap().values())
        .map(|op| op["operationId"].as_str().unwrap())
        .collect();
    let tested: BTreeSet<&str> = operations().iter().map(|op| op.id).collect();
    assert_eq!(tested, documented);
}

#[tokio::test]
async fn every_phase_five_route_needs_authentication() {
    for op in operations() {
        let (status, body) = call(&op, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{}", op.id);
        assert_eq!(body["code"], "unauthenticated", "{}", op.id);
    }
}

#[tokio::test]
async fn an_admin_reaches_every_stub() {
    for op in operations() {
        let (status, body) = call(&op, Some(ADMIN)).await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{}: {body}", op.id);
        assert_eq!(body["code"], "not_implemented", "{}", op.id);
    }
}

/// A member holds read and write but no admin scope and, by default, neither phase-5
/// permission (decision C7); a read-only token is refused every write.
#[tokio::test]
async fn scopes_and_permissions_are_checked_before_the_stub() {
    for op in operations() {
        let (member, member_body) = call(&op, Some(MEMBER)).await;
        let (reader, reader_body) = call(&op, Some(READER)).await;
        let (member_code, reader_code) = match op.needs {
            Needs::Read => ("not_implemented", "not_implemented"),
            Needs::ManageWebhooks => ("forbidden", "insufficient_scope"),
            Needs::AdminHooks | Needs::Admin => ("insufficient_scope", "insufficient_scope"),
        };
        assert_eq!(member_body["code"], member_code, "{} as member", op.id);
        assert_eq!(reader_body["code"], reader_code, "{} as reader", op.id);
        for status in [member, reader] {
            assert!(
                matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_IMPLEMENTED),
                "{}: {status}",
                op.id
            );
        }
    }
}

#[tokio::test]
async fn the_change_stream_resumes_from_last_event_id_across_origins() {
    let origin = rustdrive_http::cors::parse_origin("https://app.example.com").unwrap();
    let cors = rustdrive_http::cors::layer(&[origin]).unwrap();
    let app = app().layer(cors);
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/v1/changes/watch")
        .header("origin", "https://app.example.com")
        .header("access-control-request-method", "GET")
        .header(
            "access-control-request-headers",
            "authorization,last-event-id",
        )
        .body(Body::empty())
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let allowed = res
        .headers()
        .get("access-control-allow-headers")
        .unwrap()
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(allowed.contains("last-event-id"), "{allowed}");
}
