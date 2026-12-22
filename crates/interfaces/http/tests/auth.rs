//! Authentication through the real `Authenticator` (tasks 4.2 and 4.5): tenant selection,
//! absent role claims, the role → permission table and scope checks for every endpoint.
//!
//! Tokens are verified by `FakeAuthPort` (the Pyloros adapter has its own JWKS tests), so
//! these tests start from an `Identity` whose roles are already mapped.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::get;
use axum::{Json, Router};
use http_body_util::BodyExt;
use rustdrive_api_types::headers;
use rustdrive_application::auth::Authenticator;
use rustdrive_application::fakes::{FakeAuthPort, FakeEventBus, FakeTenantResolver, FakeWorld};
use rustdrive_application::ports::auth::{Grants, Identity};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::{EventKind, OrgId, Permission, Role, Scope, SubjectId};
use rustdrive_http::auth::{
    Admin, AdminAudit, Authenticated, CreateSharedDrive, RequireScope, Write,
};
use rustdrive_http::watch::{WatchHub, WatchSettings};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ORG_A: &str = "org-a";
const ORG_B: &str = "org-b";

fn grants(roles: &[Role], permissions: &[Permission]) -> Grants {
    Grants {
        install: std::collections::BTreeSet::new(),
        roles: roles.iter().copied().collect(),
        permissions: permissions.iter().copied().collect(),
    }
}

/// A token for `sub`, primary organization A, member of A and B, with `grants` per org.
fn identity(sub: &str, org_grants: &[(&str, Grants)], scopes: &[Scope]) -> Identity {
    Identity {
        subject: SubjectId::new(sub),
        primary_org: Some(OrgId::new(ORG_A)),
        orgs: [OrgId::new(ORG_A), OrgId::new(ORG_B)].into(),
        org_grants: org_grants
            .iter()
            .map(|(org, g)| (OrgId::new(*org), g.clone()))
            .collect(),
        global_grants: Some(Grants::default()),
        scopes: scopes.iter().copied().collect(),
        role_claims_present: true,
    }
}

fn role_token(role: Role, scopes: &[Scope]) -> Identity {
    identity(role.name(), &[(ORG_A, grants(&[role], &[]))], scopes)
}

struct Harness {
    world: FakeWorld,
    state: AppState,
}

impl Harness {
    fn new() -> Self {
        let world = FakeWorld::new();
        let port = FakeAuthPort::default();
        for role in Role::ALL {
            port.insert(role.name(), role_token(role, &Scope::ALL));
            port.insert(
                &format!("{}-read", role.name()),
                role_token(role, &[Scope::Read]),
            );
        }
        port.insert(
            "multi",
            identity(
                "carol",
                &[
                    (ORG_A, grants(&[Role::Member], &[])),
                    (ORG_B, grants(&[Role::Admin], &[])),
                ],
                &Scope::ALL,
            ),
        );
        port.insert(
            "member-auditor",
            identity(
                "dave",
                &[(ORG_A, grants(&[Role::Member], &[Permission::AdminAudit]))],
                &Scope::ALL,
            ),
        );
        let mut no_claims = role_token(Role::Member, &Scope::ALL);
        no_claims.role_claims_present = false;
        no_claims.org_grants = BTreeMap::new();
        no_claims.global_grants = None;
        port.insert("no-claims", no_claims);
        let mut orgless = role_token(Role::Member, &Scope::ALL);
        orgless.primary_org = None;
        orgless.orgs = BTreeSet::new();
        port.insert("orgless", orgless);

        let auth = Authenticator::new(Arc::new(port), Arc::new(FakeTenantResolver::default()));
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        Self { world, state }
    }

    /// The real `/v1` router, with a watch hub whose change streams end right after opening,
    /// so the tables' calls read whole answers.
    fn api(&self) -> Router {
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let egress = Arc::new(rustdrive_application::fakes::FakeEgress::default());
        let settings = WatchSettings {
            max_duration: Duration::ZERO,
            ..WatchSettings::default()
        };
        let hub = WatchHub::new(Arc::new(FakeEventBus::default()), settings);
        let app = rustdrive_http::egress::layer(router(health, self.state.clone()), egress);
        rustdrive_http::watch::layer(app, hub)
    }

    /// Probe routes that echo the context the extractors build.
    fn probe(&self) -> Router {
        Router::new()
            .route("/whoami", get(whoami))
            .route("/audit", get(audit_probe))
            .route("/shared", get(shared_probe))
            .with_state(self.state.clone())
    }
}

async fn whoami(Authenticated(ctx): Authenticated) -> Json<Value> {
    Json(json!({
        "tenant": ctx.tenant.to_string(),
        "subject": ctx.subject.as_str(),
        "roles": ctx.roles.iter().map(|r| r.name()).collect::<Vec<_>>(),
        "permissions": ctx.permissions.iter().map(|p| p.as_str()).collect::<Vec<_>>(),
    }))
}

async fn audit_probe(_caller: RequireScope<Admin, AdminAudit>) -> StatusCode {
    StatusCode::NO_CONTENT
}

async fn shared_probe(_caller: RequireScope<Write, CreateSharedDrive>) -> StatusCode {
    StatusCode::NO_CONTENT
}

fn get_as(path: &str, token: &str, tenant: Option<&str>) -> Request<Body> {
    let mut builder = Request::get(path).header("authorization", format!("Bearer {token}"));
    if let Some(org) = tenant {
        builder = builder.header(headers::TENANT, org);
    }
    builder.body(Body::empty()).unwrap()
}

async fn call(app: Router, req: Request<Body>) -> (StatusCode, axum::http::HeaderMap, Value) {
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        headers,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn whoami_as(h: &Harness, token: &str, tenant: Option<&str>) -> Value {
    let (status, _, body) = call(h.probe(), get_as("/whoami", token, tenant)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

// --- Tenant resolution (4.5) ---

#[tokio::test]
async fn the_primary_org_is_the_default_tenant() {
    let h = Harness::new();
    let default = whoami_as(&h, "multi", None).await;
    let explicit = whoami_as(&h, "multi", Some(ORG_A)).await;
    assert_eq!(default["tenant"], explicit["tenant"]);
    assert_eq!(default["roles"], json!(["member"]));
}

#[tokio::test]
async fn a_second_org_is_selected_with_the_tenant_header() {
    let h = Harness::new();
    let primary = whoami_as(&h, "multi", None).await;
    let second = whoami_as(&h, "multi", Some(ORG_B)).await;
    assert_ne!(primary["tenant"], second["tenant"]);
    assert_eq!(second["roles"], json!(["admin"]), "org_roles of org B");
    // The role table's: legal holds count only when the token grants them (retention R9).
    let mut implied: Vec<&str> = Permission::ALL.iter().map(|p| p.as_str()).collect();
    implied.retain(|p| *p != Permission::AdminLegalHold.as_str());
    let mut listed: Vec<&str> = second["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect();
    implied.sort_unstable();
    listed.sort_unstable();
    assert_eq!(listed, implied);
}

#[tokio::test]
async fn a_non_member_org_is_403_on_every_endpoint() {
    let h = Harness::new();
    let (status, _, body) = call(h.api(), get_as("/v1/drives", "multi", Some("org-z"))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
}

#[tokio::test]
async fn a_token_without_any_org_is_403_missing_org() {
    let h = Harness::new();
    let (status, _, body) = call(h.api(), get_as("/v1/drives", "orgless", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "missing_org");
}

#[tokio::test]
async fn absent_role_claims_are_503_with_retry_after() {
    let h = Harness::new();
    for path in ["/v1/drives", "/v1/admin/jobs?state=dead"] {
        let (status, headers, body) = call(h.api(), get_as(path, "no-claims", None)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(headers.contains_key("retry-after"), "{path}");
        assert_eq!(headers["content-type"], "application/problem+json");
        assert_eq!(body["code"], "role_claims_missing", "{path}");
        assert!(
            body["detail"].as_str().unwrap().contains("refresh"),
            "{body}"
        );
    }
}

#[tokio::test]
async fn org_permissions_are_united_with_the_role_table() {
    let h = Harness::new();
    let body = whoami_as(&h, "member-auditor", None).await;
    assert_eq!(
        body["permissions"],
        json!(["drive.create_shared", "drive.admin.audit"])
    );
    let (status, _, _) = call(h.probe(), get_as("/audit", "member-auditor", None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

// --- Permission extractor ---

#[tokio::test]
async fn a_missing_permission_is_403_and_an_audited_denial() {
    let h = Harness::new();
    let (status, _, body) = call(h.probe(), get_as("/audit", "member", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    let denials = h.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].payload["needed"], "drive.admin.audit");

    let (status, _, _) = call(h.probe(), get_as("/audit", "admin", None)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn scope_is_checked_before_permission_and_is_not_audited() {
    let h = Harness::new();
    let (status, _, body) = call(h.probe(), get_as("/audit", "admin-read", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "insufficient_scope");
    let denials = h.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 0);
}

#[tokio::test]
async fn guests_may_not_create_shared_drives() {
    let h = Harness::new();
    let cases = [("admin", 204), ("member", 204), ("guest", 403)];
    for (token, expected) in cases {
        let (status, _, _) = call(h.probe(), get_as("/shared", token, None)).await;
        assert_eq!(status.as_u16(), expected, "{token}");
    }
}

// --- Role × endpoint table (4.2) ---

/// Whether admin, member and guest may call an endpoint (with every scope in their token).
type Matrix = [bool; 3];
const ALL: Matrix = [true, true, true];

struct Endpoint {
    method: Method,
    path: &'static str,
    body: Option<(&'static str, &'static str)>,
    scope: Scope,
    permission: Option<Permission>,
    allowed: Matrix,
}

const F: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001";
const V: &str =
    "/v1/files/0190a5e0-0000-7000-8000-000000000001/versions/0190a5e0-0000-7000-8000-000000000002";
const U: &str = "/v1/uploads/0190a5e0-0000-7000-8000-000000000003";
const D: &str = "/v1/drives/0190a5e0-0000-7000-8000-000000000004";
const JSON: &str = "application/json";

fn ep(method: Method, path: &'static str, scope: Scope) -> Endpoint {
    Endpoint {
        method,
        path,
        body: None,
        scope,
        permission: None,
        allowed: ALL,
    }
}

impl Endpoint {
    fn json(mut self, body: &'static str) -> Self {
        self.body = Some((JSON, body));
        self
    }

    fn needs(mut self, permission: Permission, allowed: Matrix) -> Self {
        self.permission = Some(permission);
        self.allowed = allowed;
        self
    }

    /// Only these roles may call it, by a role rule rather than a permission (the label
    /// catalog, decision C13; access keys); the others get 403 `forbidden`.
    fn roles(mut self, allowed: Matrix) -> Self {
        self.allowed = allowed;
        self
    }

    fn request(&self, token: &str) -> Request<Body> {
        let builder = Request::builder()
            .method(self.method.clone())
            .uri(self.path)
            .header("authorization", format!("Bearer {token}"));
        match self.body {
            Some((content_type, body)) => builder
                .header("content-type", content_type)
                .body(Body::from(body)),
            None => builder.body(Body::empty()),
        }
        .unwrap()
    }

    fn label(&self) -> String {
        format!("{} {}", self.method, self.path)
    }
}

/// Every authenticated phase-1 endpoint with its scope and permission.
#[allow(clippy::too_many_lines, reason = "a flat table")]
fn endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    let admin_only = [true, false, false];
    vec![
        ep(M::POST, "/v1/files", SW).json(
            r#"{"kind":"folder","parentId":"0190a5e0-0000-7000-8000-000000000009","name":"R"}"#,
        ),
        Endpoint {
            body: Some(("text/plain", "hello")),
            ..ep(
                M::POST,
                "/v1/files?uploadType=media&name=a.txt&parentId=0190a5e0-0000-7000-8000-000000000009",
                SW,
            )
        },
        ep(
            M::GET,
            "/v1/files?parentId=0190a5e0-0000-7000-8000-000000000009",
            SR,
        ),
        ep(M::GET, F, SR),
        ep(M::PATCH, F, SW).json(r#"{"name":"b"}"#),
        ep(M::DELETE, F, SW),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/copy",
            SW,
        )
        .json(r#"{"parentId":"0190a5e0-0000-7000-8000-000000000009"}"#),
        ep(
            M::GET,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/content",
            SR,
        ),
        ep(
            M::GET,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/thumbnail",
            SR,
        ),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/trash",
            SW,
        ),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/restore",
            SW,
        ),
        ep(
            M::GET,
            "/v1/trash?driveId=0190a5e0-0000-7000-8000-000000000004",
            SR,
        ),
        ep(
            M::DELETE,
            "/v1/trash?driveId=0190a5e0-0000-7000-8000-000000000004",
            SW,
        ),
        ep(M::POST, "/v1/uploads", SW),
        ep(M::HEAD, U, SW),
        ep(M::PATCH, U, SW),
        ep(M::DELETE, U, SW),
        ep(
            M::GET,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/versions",
            SR,
        ),
        ep(M::GET, V, SR),
        ep(M::PATCH, V, SW).json(r#"{"label":"final"}"#),
        ep(M::DELETE, V, SW),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/versions/0190a5e0-0000-7000-8000-000000000002/restore",
            SW,
        ),
        ep(M::GET, "/v1/drives", SR),
        ep(M::POST, "/v1/drives", SW)
            .json(r#"{"name":"Team"}"#)
            .needs(P::CreateSharedDrive, [true, true, false]),
        ep(M::GET, D, SR),
        ep(M::PATCH, D, SW).json(r#"{"name":"Team 2"}"#),
        ep(
            M::GET,
            "/v1/drives/0190a5e0-0000-7000-8000-000000000004/members",
            SR,
        ),
        ep(
            M::PUT,
            "/v1/drives/0190a5e0-0000-7000-8000-000000000004/members/carol",
            SW,
        )
        .json(r#"{"role":"member"}"#),
        ep(
            M::DELETE,
            "/v1/drives/0190a5e0-0000-7000-8000-000000000004/members/carol",
            SW,
        ),
        ep(M::GET, "/v1/changes/start-cursor", SR),
        ep(M::GET, "/v1/changes?cursor=abc", SR),
        ep(M::GET, "/v1/admin/audit", SA).needs(P::AdminAudit, admin_only),
        ep(M::GET, "/v1/admin/audit/export", SA).needs(P::AdminAudit, admin_only),
        ep(M::POST, "/v1/admin/audit/verify", SA)
            .json("{}")
            .needs(P::AdminAudit, admin_only),
        ep(M::GET, "/v1/admin/keys", SA).needs(P::AdminKeys, admin_only),
        ep(M::POST, "/v1/admin/keys/rotate", SA).needs(P::AdminKeys, admin_only),
        ep(M::POST, "/v1/admin/keys/shred", SA)
            .json(r#"{"target":"blob","versionId":"0190a5e0-0000-7000-8000-000000000002"}"#)
            .needs(P::AdminKeys, admin_only),
        ep(M::GET, "/v1/admin/jobs?state=dead", SA).needs(P::AdminJobs, admin_only),
        ep(
            M::POST,
            "/v1/admin/jobs/0190a5e0-0000-7000-8000-000000000005/requeue",
            SA,
        )
        .needs(P::AdminJobs, admin_only),
    ]
    .into_iter()
    .chain(sharing_endpoints())
    .chain(metadata_endpoints())
    .chain(protocol_endpoints())
    .chain(phase_five_endpoints())
    .chain(phase_six_endpoints())
    .chain(usage_endpoints())
    .chain(retention_endpoints())
    .chain(ai_endpoints())
    .collect()
}

/// Retention policies need `drive.admin.retention`, which the admin role carries. Legal holds
/// need `drive.admin.legal_hold`, which no role does: only a token that names it passes
/// (retention R9, `retention.rs`).
fn retention_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::Admin as SA;
    const POLICY: &str = "/v1/admin/retention/policies/tenant";
    const HOLD: &str = "/v1/admin/legal-holds/0190a5e0-0000-7000-8000-000000000011";
    const HOLD_TARGETS: &str = "/v1/admin/legal-holds/0190a5e0-0000-7000-8000-000000000011/targets";
    let (admin_only, nobody) = ([true, false, false], [false, false, false]);
    vec![
        ep(M::GET, "/v1/admin/retention/policies", SA).needs(P::AdminRetention, admin_only),
        ep(M::GET, POLICY, SA).needs(P::AdminRetention, admin_only),
        ep(M::POST, "/v1/admin/retention/policies/preview", SA)
            .json(r#"{"scope":"tenant","rules":{"trashDays":7}}"#)
            .needs(P::AdminRetention, admin_only),
        ep(M::PUT, POLICY, SA)
            .json(r#"{"rules":{"trashDays":"forever"}}"#)
            .needs(P::AdminRetention, admin_only),
        ep(M::DELETE, "/v1/admin/retention/policies/tenant/pending", SA)
            .needs(P::AdminRetention, admin_only),
        ep(M::GET, "/v1/admin/legal-holds", SA).needs(P::AdminLegalHold, nobody),
        ep(M::POST, "/v1/admin/legal-holds", SA)
            .json(r#"{"name":"Case","reason":"suit","targets":[{"user":"carol"}]}"#)
            .needs(P::AdminLegalHold, nobody),
        ep(M::GET, HOLD, SA).needs(P::AdminLegalHold, nobody),
        ep(M::GET, HOLD_TARGETS, SA).needs(P::AdminLegalHold, nobody),
        ep(M::POST, HOLD_TARGETS, SA)
            .json(r#"{"targets":[{"user":"carol"}]}"#)
            .needs(P::AdminLegalHold, nobody),
        ep(
            M::POST,
            "/v1/admin/legal-holds/0190a5e0-0000-7000-8000-000000000011/release",
            SA,
        )
        .json(r#"{"reason":"settled","confirmName":"Case"}"#)
        .needs(P::AdminLegalHold, nobody),
    ]
}

/// Storage usage (quotas): every role reads `/v1/usage`; the tenant admin's routes need
/// `drive.admin.quotas` and the admin scope (a cap also the write scope, checked after).
fn usage_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR};
    let admin_only = [true, false, false];
    let cap = "/v1/admin/usage/users/carol/cap";
    vec![
        ep(M::GET, "/v1/usage", SR),
        ep(M::GET, "/v1/admin/usage", SA).needs(P::AdminQuotas, admin_only),
        ep(M::GET, "/v1/admin/usage/users", SA).needs(P::AdminQuotas, admin_only),
        ep(M::PUT, cap, SA)
            .json(r#"{"capBytes":5}"#)
            .needs(P::AdminQuotas, admin_only),
        ep(M::DELETE, cap, SA).needs(P::AdminQuotas, admin_only),
        ep(M::POST, "/v1/admin/usage/refresh-plan", SA).needs(P::AdminQuotas, admin_only),
        ep(M::GET, "/v1/admin/usage/snapshots", SA).needs(P::AdminQuotas, admin_only),
    ]
}

const WEBHOOK: &str = "/v1/webhooks/0190a5e0-0000-7000-8000-00000000000d";
const HOOK: &str = "/v1/hooks/0190a5e0-0000-7000-8000-00000000000e";
const BINDING: &str = "/v1/hook-bindings/0190a5e0-0000-7000-8000-00000000000f";

/// The phase-5 endpoints (contract stubs until their wave-2 streams land): webhook writes need
/// `drive.webhooks.manage`, the egress allowlist the admin role.
fn phase_five_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    let admin_only = [true, false, false];
    vec![
        ep(M::GET, "/v1/changes/watch", SR),
        ep(M::GET, "/v1/webhooks", SR),
        ep(M::POST, "/v1/webhooks", SW)
            .json(r#"{"targetUrl":"https://hooks.example.com/rd"}"#)
            .needs(P::ManageWebhooks, admin_only),
        ep(M::GET, WEBHOOK, SR),
        ep(M::PATCH, WEBHOOK, SW)
            .json(r#"{"active":false}"#)
            .needs(P::ManageWebhooks, admin_only),
        ep(M::DELETE, WEBHOOK, SW).needs(P::ManageWebhooks, admin_only),
        ep(
            M::GET,
            "/v1/webhooks/0190a5e0-0000-7000-8000-00000000000d/deliveries",
            SR,
        ),
        ep(
            M::POST,
            "/v1/webhooks/0190a5e0-0000-7000-8000-00000000000d/replay?from=abc",
            SW,
        )
        .needs(P::ManageWebhooks, admin_only),
        ep(M::GET, "/v1/admin/egress-allowlist", SA).roles(admin_only),
        ep(M::PUT, "/v1/admin/egress-allowlist", SA)
            .json(r#"{"hosts":null}"#)
            .roles(admin_only),
    ]
    .into_iter()
    .chain(hook_endpoints())
    .collect()
}

const FOLDER_SITE: &str = "/v1/folders/0190a5e0-0000-7000-8000-000000000010/site";

/// The phase-6 endpoints (contract stubs until their wave-2 streams land): pins, archives and
/// publishes need their permission (admins by default, decision C3), the tenant settings the
/// admin role, anchoring also `drive.admin.audit`.
fn phase_six_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    let admin_only = [true, false, false];
    let pin = "/v1/files/0190a5e0-0000-7000-8000-000000000001/ipfs/pin";
    vec![
        ep(M::POST, pin, SW).needs(P::PinIpfs, admin_only),
        ep(M::DELETE, pin, SW).needs(P::PinIpfs, admin_only),
        ep(
            M::GET,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/storage",
            SR,
        ),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/arweave",
            SW,
        )
        .json(r#"{"mode":"full"}"#)
        .needs(P::ArweaveUpload, admin_only),
        ep(M::POST, FOLDER_SITE, SW)
            .json(r#"{"target":"rustdrive","slug":"handbook"}"#)
            .needs(P::PublishSite, admin_only),
        ep(M::GET, FOLDER_SITE, SR),
        ep(M::DELETE, FOLDER_SITE, SW).needs(P::PublishSite, admin_only),
        ep(M::GET, "/v1/sites", SR),
        ep(M::GET, "/v1/admin/ipfs/remote-pinning", SA).roles(admin_only),
        ep(M::PUT, "/v1/admin/ipfs/remote-pinning", SA)
            .json(r#"{"endpoint":"https://pins.example.com","token":"t","enabled":true}"#)
            .roles(admin_only),
        ep(M::GET, "/v1/admin/credits", SA).roles(admin_only),
        ep(M::GET, "/v1/admin/audit/anchoring", SA).needs(P::AdminAudit, admin_only),
        ep(M::PUT, "/v1/admin/audit/anchoring", SA)
            .json(r#"{"enabled":true,"intervalMinutes":60}"#)
            .needs(P::AdminAudit, admin_only),
    ]
}

/// AI insights of a file, and the organization's consent (`drive.admin.ai`).
fn ai_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    let admin_only = [true, false, false];
    let insights = "/v1/files/0190a5e0-0000-7000-8000-000000000001/insights";
    vec![
        ep(M::GET, insights, SR),
        ep(M::POST, insights, SW),
        ep(M::DELETE, insights, SW),
        ep(M::GET, "/v1/admin/ai", SA).needs(P::AdminAi, admin_only),
        ep(M::PUT, "/v1/admin/ai", SA)
            .json(r#"{"enabled":false}"#)
            .needs(P::AdminAi, admin_only),
    ]
}

/// The phase-5 hook component and binding endpoints: `drive.admin.hooks`.
fn hook_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::Admin as SA;
    let admin_only = [true, false, false];
    vec![
        ep(M::POST, "/v1/hooks?name=invoice_check", SA).needs(P::AdminHooks, admin_only),
        ep(M::GET, "/v1/hooks", SA).needs(P::AdminHooks, admin_only),
        ep(M::GET, HOOK, SA).needs(P::AdminHooks, admin_only),
        ep(
            M::POST,
            "/v1/hooks/0190a5e0-0000-7000-8000-00000000000e/test?name=a.pdf",
            SA,
        )
        .needs(P::AdminHooks, admin_only),
        ep(
            M::GET,
            "/v1/hooks/0190a5e0-0000-7000-8000-00000000000e/runs",
            SA,
        )
        .needs(P::AdminHooks, admin_only),
        ep(M::GET, "/v1/hook-bindings", SA).needs(P::AdminHooks, admin_only),
        ep(M::POST, "/v1/hook-bindings", SA)
            .json(
                r#"{"componentId":"0190a5e0-0000-7000-8000-00000000000e","trigger":"pre_commit"}"#,
            )
            .needs(P::AdminHooks, admin_only),
        ep(M::PATCH, BINDING, SA)
            .json(r#"{"enabled":true}"#)
            .needs(P::AdminHooks, admin_only),
        ep(M::DELETE, BINDING, SA).needs(P::AdminHooks, admin_only),
    ]
}

/// The authenticated phase-4a endpoints: access keys and bucket aliases. Guests create no
/// credential (access-keys spec); bucket aliases are for the admin role only.
fn protocol_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    vec![
        ep(M::POST, "/v1/access-keys", SW)
            .json(r#"{"kind":"webdav","label":"backup"}"#)
            .roles([true, true, false]),
        ep(M::GET, "/v1/access-keys", SR),
        ep(M::DELETE, "/v1/access-keys/RDKABCDEFGHIJKLMNOPQ", SW),
        ep(M::GET, "/v1/admin/bucket-aliases", SA).roles([true, false, false]),
        ep(M::POST, "/v1/admin/bucket-aliases", SA)
            .json(r#"{"name":"invoices","folderId":"0190a5e0-0000-7000-8000-000000000009"}"#)
            .roles([true, false, false]),
        ep(M::DELETE, "/v1/admin/bucket-aliases/invoices", SA).roles([true, false, false]),
    ]
}

const METADATA: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001/metadata/legal.contract";
const LABEL: &str = "/v1/labels/0190a5e0-0000-7000-8000-00000000000a";
const FILE_LABEL: &str =
    "/v1/files/0190a5e0-0000-7000-8000-000000000001/labels/0190a5e0-0000-7000-8000-00000000000a";
const ANNOTATIONS: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001/annotations";
const ANNOTATION: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001/annotations/0190a5e0-0000-7000-8000-00000000000b";
const COMMENTS: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001/comments";
const COMMENT: &str =
    "/v1/files/0190a5e0-0000-7000-8000-000000000001/comments/0190a5e0-0000-7000-8000-00000000000c";

/// The authenticated phase-3 endpoints: metadata, schemas, labels, annotations and comments.
fn metadata_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    let anchor = r#"{"anchor":{"type":"text_range","start":0,"end":4},"body":{"text":"x"}}"#;
    vec![
        ep(M::GET, METADATA, SR),
        ep(M::PUT, METADATA, SW).json(r#"{"status":"signed"}"#),
        Endpoint {
            body: Some(("application/merge-patch+json", r#"{"status":null}"#)),
            ..ep(M::PATCH, METADATA, SW)
        },
        ep(M::DELETE, METADATA, SW),
        ep(M::GET, "/v1/metadata-schemas", SR),
        ep(M::POST, "/v1/metadata-schemas", SA)
            .json(r#"{"namespace":"legal.contract","schema":{"type":"object"}}"#)
            .needs(P::AdminMetadataSchemas, [true, false, false]),
        ep(M::GET, "/v1/metadata-schemas/legal.contract", SR),
        ep(M::GET, "/v1/labels", SR),
        ep(M::POST, "/v1/labels", SW)
            .json(r##"{"name":"finance","color":"#2e7d32"}"##)
            .roles([true, true, false]),
        ep(M::PATCH, LABEL, SA)
            .json(r#"{"name":"money"}"#)
            .roles([true, false, false]),
        ep(M::DELETE, LABEL, SA).roles([true, false, false]),
        ep(M::PUT, FILE_LABEL, SW),
        ep(M::DELETE, FILE_LABEL, SW),
        ep(M::GET, ANNOTATIONS, SR),
        ep(M::POST, ANNOTATIONS, SW).json(anchor),
        ep(M::GET, ANNOTATION, SR),
        ep(M::PATCH, ANNOTATION, SW).json(r#"{"resolved":true}"#),
        ep(M::DELETE, ANNOTATION, SW),
        ep(M::GET, COMMENTS, SR),
        ep(M::POST, COMMENTS, SW).json(r#"{"body":"hello"}"#),
        ep(M::GET, COMMENT, SR),
        ep(M::PATCH, COMMENT, SW).json(r#"{"resolved":true}"#),
        ep(M::DELETE, COMMENT, SW),
    ]
}

const PERMISSION: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001/permissions/0190a5e0-0000-7000-8000-000000000006";
const GROUP: &str = "/v1/admin/groups/0190a5e0-0000-7000-8000-000000000007";
const GROUP_MEMBER: &str = "/v1/admin/groups/0190a5e0-0000-7000-8000-000000000007/members/carol";
const REQUEST: &str = "/v1/requests/0190a5e0-0000-7000-8000-000000000008";

/// The authenticated phase-2 endpoints: grants, links, file requests and groups.
fn sharing_endpoints() -> Vec<Endpoint> {
    use Method as M;
    use Permission as P;
    use Scope::{Admin as SA, Read as SR, Write as SW};
    let admin_only = [true, false, false];
    let user = r#"{"subject":{"type":"user","id":"carol"},"role":"viewer"}"#;
    vec![
        ep(
            M::GET,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/permissions",
            SR,
        ),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/permissions",
            SW,
        )
        .json(user),
        ep(M::PATCH, PERMISSION, SW).json(r#"{"role":"editor"}"#),
        ep(M::DELETE, PERMISSION, SW),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/transfer-ownership",
            SW,
        )
        .json(r#"{"newOwner":"carol"}"#),
        ep(M::GET, "/v1/shared-with-me", SR),
        ep(
            M::GET,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/links",
            SR,
        ),
        ep(
            M::POST,
            "/v1/files/0190a5e0-0000-7000-8000-000000000001/links",
            SW,
        )
        .json(r#"{"role":"view"}"#),
        ep(
            M::DELETE,
            "/v1/links/0190a5e0-0000-7000-8000-000000000005",
            SW,
        ),
        ep(
            M::GET,
            "/v1/folders/0190a5e0-0000-7000-8000-000000000009/requests",
            SR,
        ),
        ep(
            M::POST,
            "/v1/folders/0190a5e0-0000-7000-8000-000000000009/requests",
            SW,
        )
        .json(r#"{"title":"Receipts"}"#),
        ep(M::PATCH, REQUEST, SW).json(r#"{"closed":true}"#),
        ep(M::DELETE, REQUEST, SW),
        ep(M::GET, "/v1/admin/groups", SA).needs(P::AdminGroups, admin_only),
        ep(M::POST, "/v1/admin/groups", SA)
            .json(r#"{"name":"Finance"}"#)
            .needs(P::AdminGroups, admin_only),
        ep(M::DELETE, GROUP, SA).needs(P::AdminGroups, admin_only),
        ep(
            M::GET,
            "/v1/admin/groups/0190a5e0-0000-7000-8000-000000000007/members",
            SA,
        )
        .needs(P::AdminGroups, admin_only),
        ep(M::PUT, GROUP_MEMBER, SA).needs(P::AdminGroups, admin_only),
        ep(M::DELETE, GROUP_MEMBER, SA).needs(P::AdminGroups, admin_only),
        ep(M::GET, "/v1/me", SR),
    ]
}

/// The operations a client may call without a bearer token: the share-link and file-request
/// routes, whose credential is the token in the path. File requests take an optional bearer
/// token (sign-in requests need it).
const PUBLIC_OPERATIONS: [&str; 5] = [
    "downloadLinkContent",
    "getLinkThumbnail",
    "openFileRequest",
    "openLink",
    "uploadToFileRequest",
];

/// Every documented operation (`OPTIONS` excluded): its ID and whether it requires a bearer
/// token, i.e. names a security requirement and no empty (optional) one. The operator API
/// (`/v1/operator/*`, mounted only with `operator.enabled`) has its own suite,
/// `operator_api.rs`, and the operator table of `authz_matrix.rs`.
fn documented_operations() -> Vec<(String, bool)> {
    let doc = rustdrive_http::openapi();
    let mut out = Vec::new();
    let tenant_paths = doc
        .paths
        .paths
        .iter()
        .filter(|(path, _)| !path.starts_with("/v1/operator/"));
    for (_, item) in tenant_paths {
        let ops = [
            &item.get,
            &item.put,
            &item.post,
            &item.delete,
            &item.patch,
            &item.head,
        ];
        for op in ops.into_iter().flatten() {
            let security = serde_json::to_value(&op.security).unwrap();
            let requirements = security.as_array().cloned().unwrap_or_default();
            let required = !requirements.is_empty()
                && requirements
                    .iter()
                    .all(|r| r.as_object().is_some_and(|r| !r.is_empty()));
            out.push((op.operation_id.clone().unwrap_or_default(), required));
        }
    }
    out
}

fn is_auth_failure(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::SERVICE_UNAVAILABLE
    )
}

#[tokio::test]
async fn the_table_covers_every_authenticated_operation() {
    let operations = documented_operations();
    let mut public: Vec<&str> = operations
        .iter()
        .filter(|(_, required)| !required)
        .map(|(id, _)| id.as_str())
        .collect();
    public.sort_unstable();
    assert_eq!(
        public, PUBLIC_OPERATIONS,
        "exactly these operations may be called without a bearer token"
    );
    // POST /v1/files is one operation with two forms; OPTIONS /v1/uploads is not counted.
    assert_eq!(
        endpoints().len(),
        operations.len() - PUBLIC_OPERATIONS.len() + 1
    );
}

/// With every scope, a role passes authentication on every endpoint whose permission it holds,
/// and its context holds exactly the permissions the table grants.
#[tokio::test]
async fn role_by_endpoint_table() {
    let h = Harness::new();
    let roles = [Role::Admin, Role::Member, Role::Guest];
    for endpoint in endpoints() {
        for (i, role) in roles.iter().enumerate() {
            let label = format!("{} as {}", endpoint.label(), role.name());
            let allowed = endpoint.allowed[i];
            let ctx = whoami_as(&h, role.name(), None).await;
            if let Some(p) = endpoint.permission {
                let held = ctx["permissions"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(p.as_str()));
                assert_eq!(held, allowed, "{label}: {p}");
            }
            if allowed {
                let (status, _, body) = call(h.api(), endpoint.request(role.name())).await;
                assert!(!is_auth_failure(status), "{label}: {status} {body}");
            }
        }
    }
}

/// With every scope, a role lacking an endpoint's permission gets 403 `forbidden`.
#[tokio::test]
async fn permission_denials_by_endpoint_table() {
    let h = Harness::new();
    let roles = [Role::Admin, Role::Member, Role::Guest];
    for endpoint in endpoints() {
        for (i, role) in roles.iter().enumerate() {
            if endpoint.allowed[i] {
                continue;
            }
            let label = format!("{} as {}", endpoint.label(), role.name());
            let (status, _, body) = call(h.api(), endpoint.request(role.name())).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{label}: {body}");
            assert_eq!(body["code"], "forbidden", "{label}");
        }
    }
}

/// A read-only token reaches read endpoints only; the rest are 403 `insufficient_scope`.
#[tokio::test]
async fn scope_by_endpoint_table() {
    let h = Harness::new();
    for endpoint in endpoints() {
        for role in Role::ALL {
            let token = format!("{}-read", role.name());
            let label = format!("{} as {token}", endpoint.label());
            let (status, _, body) = call(h.api(), endpoint.request(&token)).await;
            if endpoint.scope == Scope::Read {
                assert!(!is_auth_failure(status), "{label}: {status} {body}");
            } else {
                assert_eq!(status, StatusCode::FORBIDDEN, "{label}");
                if endpoint.method != Method::HEAD {
                    assert_eq!(body["code"], "insufficient_scope", "{label}");
                }
            }
        }
    }
}

#[tokio::test]
async fn unauthenticated_requests_are_401_everywhere() {
    let h = Harness::new();
    for endpoint in endpoints() {
        let (status, headers, _) = call(h.api(), endpoint.request("forged")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{}", endpoint.label());
        assert!(headers.contains_key("www-authenticate"));
    }
}
