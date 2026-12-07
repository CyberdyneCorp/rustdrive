//! The phase-6 REST contract (W1-CORE): the storage, publishing and settings routes
//! authenticate first (401), check the scope (403 `insufficient_scope`), the product
//! permission (403 `forbidden`) and the admin role, and answer 501 `not_implemented` until
//! their wave-2 streams land. Each stream replaces its rows with real tests.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::{Permission, Role, Scope};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const MEMBER: &str = "member-token";
const GRANTED: &str = "granted-member-token";
const READER: &str = "reader-token";
const ADMIN: &str = "admin-token";
const SCOPED_MEMBER: &str = "admin-scoped-member-token";
const ID: &str = "00000000-0000-0000-0000-00000000beef";

fn app() -> axum::Router {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    // A member whose organization grants the three phase-6 permissions (decision C3).
    let mut granted = world.ctx("carol");
    granted.permissions.extend([
        Permission::PinIpfs,
        Permission::ArweaveUpload,
        Permission::PublishSite,
    ]);
    auth.insert(GRANTED, granted);
    let mut reader = world.ctx("bob");
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    auth.insert(ADMIN, world.admin_ctx("root"));
    // Every scope and permission, but the member role: the admin role is still required.
    let mut scoped = world.admin_ctx("dave");
    scoped.roles = BTreeSet::from([Role::Member]);
    auth.insert(SCOPED_MEMBER, scoped);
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
    /// `rustdrive:write` and one of the phase-6 permissions.
    Write(Permission),
    /// `rustdrive:admin` and the admin role.
    AdminRole,
    /// `rustdrive:admin`, `drive.admin.audit` and the admin role.
    AuditAdmin,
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

/// Operations implemented by their wave-2 stream, each tested in that stream's own suite.
const IMPLEMENTED: [&str; 5] = [
    // W2-IPFS-PIN: tests/ipfs.rs and tests/storage.rs.
    "pinFile",
    "unpinFile",
    "getFileStorage",
    "getRemotePinning",
    "putRemotePinning",
];

/// Every phase-6 operation, implemented or not.
fn all_operations() -> Vec<Op> {
    let mut ops = storage_operations();
    ops.extend(site_operations());
    ops.extend(settings_operations());
    ops
}

/// The operations still answering 501.
fn operations() -> Vec<Op> {
    all_operations()
        .into_iter()
        .filter(|op| !IMPLEMENTED.contains(&op.id))
        .collect()
}

fn storage_operations() -> Vec<Op> {
    use Needs::{Read, Write};
    vec![
        op(
            "pinFile",
            Method::POST,
            "/v1/files/{id}/ipfs/pin",
            Write(Permission::PinIpfs),
        ),
        op(
            "unpinFile",
            Method::DELETE,
            "/v1/files/{id}/ipfs/pin",
            Write(Permission::PinIpfs),
        ),
        op(
            "getFileStorage",
            Method::GET,
            "/v1/files/{id}/storage",
            Read,
        ),
        with_body(
            op(
                "archiveFile",
                Method::POST,
                "/v1/files/{id}/arweave",
                Write(Permission::ArweaveUpload),
            ),
            json!({"mode": "anchor"}),
        ),
    ]
}

fn site_operations() -> Vec<Op> {
    use Needs::{Read, Write};
    vec![
        with_body(
            op(
                "publishSite",
                Method::POST,
                "/v1/folders/{id}/site",
                Write(Permission::PublishSite),
            ),
            json!({"target": "rustdrive", "slug": "handbook"}),
        ),
        op("getFolderSite", Method::GET, "/v1/folders/{id}/site", Read),
        op(
            "unpublishSite",
            Method::DELETE,
            "/v1/folders/{id}/site",
            Write(Permission::PublishSite),
        ),
        op("listSites", Method::GET, "/v1/sites", Read),
    ]
}

fn settings_operations() -> Vec<Op> {
    use Needs::{AdminRole, AuditAdmin};
    vec![
        op(
            "getRemotePinning",
            Method::GET,
            "/v1/admin/ipfs/remote-pinning",
            AdminRole,
        ),
        with_body(
            op(
                "putRemotePinning",
                Method::PUT,
                "/v1/admin/ipfs/remote-pinning",
                AdminRole,
            ),
            json!({"endpoint": "https://pins.example.com", "token": "t", "enabled": true}),
        ),
        op("getCredits", Method::GET, "/v1/admin/credits", AdminRole),
        op(
            "getAuditAnchoring",
            Method::GET,
            "/v1/admin/audit/anchoring",
            AuditAdmin,
        ),
        with_body(
            op(
                "putAuditAnchoring",
                Method::PUT,
                "/v1/admin/audit/anchoring",
                AuditAdmin,
            ),
            json!({"enabled": true, "intervalMinutes": 60}),
        ),
    ]
}

async fn call(op: &Op, token: Option<&str>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(op.method.clone()).uri(&op.path);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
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

/// The paths phase 6 adds.
const PREFIXES: [&str; 8] = [
    "/v1/files/{fileId}/ipfs",
    "/v1/files/{fileId}/storage",
    "/v1/files/{fileId}/arweave",
    "/v1/folders/{folderId}/site",
    "/v1/sites",
    "/v1/admin/ipfs",
    "/v1/admin/credits",
    "/v1/admin/audit/anchoring",
];

#[test]
fn the_table_covers_every_phase_six_operation() {
    let doc: Value =
        serde_json::from_str(include_str!("../../../../openapi/rustdrive.json")).unwrap();
    let documented: BTreeSet<&str> = doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(path, _)| PREFIXES.iter().any(|p| path.starts_with(p)))
        .flat_map(|(_, item)| item.as_object().unwrap().values())
        .map(|op| op["operationId"].as_str().unwrap())
        .collect();
    let tested: BTreeSet<&str> = all_operations().iter().map(|op| op.id).collect();
    assert_eq!(tested, documented);
    assert_eq!(tested.len(), 13);
}

#[tokio::test]
async fn every_phase_six_route_needs_authentication() {
    for op in all_operations() {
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

/// What a caller gets before the stub: the scope first, then the permission, then the role.
fn expected(op: &Op, token: &str) -> &'static str {
    let admin = matches!(op.needs, Needs::AdminRole | Needs::AuditAdmin);
    let write = matches!(op.needs, Needs::Write(_));
    if (write && token == READER) || (admin && token != SCOPED_MEMBER) {
        "insufficient_scope"
    } else if (write && token == MEMBER) || admin {
        "forbidden"
    } else {
        "not_implemented"
    }
}

/// Members hold none of the phase-6 permissions by default (open question 4); an organization
/// grant opens the routes; the tenant settings need the admin role whatever the token holds.
#[tokio::test]
async fn scopes_permissions_and_roles_are_checked_before_the_stub() {
    for op in operations() {
        for token in [MEMBER, GRANTED, READER, SCOPED_MEMBER] {
            let (status, body) = call(&op, Some(token)).await;
            let code = expected(&op, token);
            assert_eq!(body["code"], code, "{} as {token}: {body}", op.id);
            let want = if code == "not_implemented" {
                StatusCode::NOT_IMPLEMENTED
            } else {
                StatusCode::FORBIDDEN
            };
            assert_eq!(status, want, "{} as {token}", op.id);
        }
    }
}

#[tokio::test]
async fn unknown_fields_in_confirmable_requests_are_refused() {
    let archive = with_body(
        op(
            "archiveFile",
            Method::POST,
            "/v1/files/{id}/arweave",
            Needs::Write(Permission::ArweaveUpload),
        ),
        json!({"mode": "full", "cost": "0"}),
    );
    let (status, body) = call(&archive, Some(ADMIN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let publish = with_body(
        op(
            "publishSite",
            Method::POST,
            "/v1/folders/{id}/site",
            Needs::Write(Permission::PublishSite),
        ),
        json!({"target": "rustdrive", "slug": "handbook", "fileCount": 1}),
    );
    let (status, body) = call(&publish, Some(ADMIN)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}
