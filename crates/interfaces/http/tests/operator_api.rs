//! `/v1/operator/*` (tui-console K11, K12, K21 "HTTP" row) through the real `Authenticator`
//! with an operator organization, over the application fakes: off is 404, the scope and the
//! install permission are checked in that order, a denial is audited in the caller's tenant,
//! an undecided caller is 503, paging, limits, the cache's single fan-out, and `/v1/me`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use rustdrive_application::AppError;
use rustdrive_application::auth::Authenticator;
use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
use rustdrive_application::fakes::{
    FakeAuthPort, FakeClock, FakeIds, FakeOperatorCatalog, FakeRateLimiter, FakeShardReports,
    FakeTenantResolver, FakeWorld,
};
use rustdrive_application::operator::{
    AnswerCache, NodeInfo, OperatorLimit, OperatorServices, OperatorShard,
};
use rustdrive_application::ports::auth::{Grants, Identity};
use rustdrive_application::ports::tenant_moves::{MoveId, TenantMove};
use rustdrive_application::ports::{Clock, RateKey, RateLimiter};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::tenancy::reports::{
    AuditState, QuotaFigures, TenantUsage, UsageSnapshotRow,
};
use rustdrive_domain::shard::{
    MoveMode, MoveStep, Placement, PlacementEpoch, PlacementState, RouteKey, RoutingKeyKind, Shard,
    ShardId, VerifyMode,
};
use rustdrive_domain::{
    EventKind, InstallPermission, Level, OrgId, Permission, PlanName, PlanStatus, Rate, Role,
    Scope, SubjectId, TenantId,
};
use rustdrive_http::{ApiState, AppState, PageTokens, router, router_with_operator};
use serde_json::Value;
use time::OffsetDateTime;
use tower::ServiceExt;
use uuid::Uuid;

const OPERATOR: &str = "operator";
const NO_ADMIN_SCOPE: &str = "operator-without-admin-scope";
const ACME_ADMIN: &str = "acme-admin-granting-itself";
const OPS_ADMIN: &str = "ops-admin-without-permission";
const NO_CLAIMS: &str = "operator-without-role-claims";

fn identity(subject: &str, org: &str, grants: Grants, scopes: &[Scope]) -> Identity {
    let org = OrgId::new(org);
    Identity {
        subject: SubjectId::new(subject),
        primary_org: Some(org.clone()),
        orgs: BTreeSet::from([org.clone()]),
        org_grants: BTreeMap::from([(org, grants)]),
        global_grants: None,
        scopes: scopes.iter().copied().collect(),
        role_claims_present: true,
    }
}

fn operator_grants() -> Grants {
    Grants {
        roles: BTreeSet::from([Role::Member]),
        install: BTreeSet::from([InstallPermission::OperatorRead]),
        ..Grants::default()
    }
}

fn admin_grants() -> Grants {
    Grants {
        roles: BTreeSet::from([Role::Admin]),
        permissions: Permission::ALL.into_iter().collect(),
        ..Grants::default()
    }
}

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

struct Fixture {
    tenants: FakeWorld,
    catalog: Arc<FakeOperatorCatalog>,
    directory: Arc<FakeTenantDirectory>,
    s0: Arc<FakeShardReports>,
    services: OperatorServices,
    state: AppState,
}

impl Fixture {
    fn new() -> Self {
        let world = FakeWorld::new();
        let port = FakeAuthPort::default();
        let all = Scope::ALL;
        port.insert(OPERATOR, identity("op", "ops", operator_grants(), &all));
        let read_write = [Scope::Read, Scope::Write];
        port.insert(
            NO_ADMIN_SCOPE,
            identity("op", "ops", operator_grants(), &read_write),
        );
        let mut self_granted = admin_grants();
        self_granted.install.insert(InstallPermission::OperatorRead);
        port.insert(ACME_ADMIN, identity("mallory", "acme", self_granted, &all));
        port.insert(OPS_ADMIN, identity("bob", "ops", admin_grants(), &all));
        let mut no_claims = identity("op", "ops", operator_grants(), &all);
        no_claims.role_claims_present = false;
        port.insert(NO_CLAIMS, no_claims);
        let tenants = FakeTenantResolver::default();
        for org in ["ops", "acme"] {
            tenants.insert(org, world.tenant());
        }
        let auth = Authenticator::new(Arc::new(port), Arc::new(tenants))
            .with_operator_org(OrgId::new("ops"));
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        let catalog = Arc::new(FakeOperatorCatalog::default());
        let directory = Arc::new(FakeTenantDirectory::new(Arc::new(FakeIds::default())));
        directory.add_shard(Shard::open(shard("s0")));
        let s0 = Arc::new(FakeShardReports::default());
        let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
        let services = OperatorServices {
            catalog: catalog.clone(),
            directory: directory.clone(),
            shards: vec![OperatorShard {
                id: shard("s0"),
                reports: s0.clone(),
                probe: None,
            }],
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
        };
        Self {
            tenants: world,
            catalog,
            directory,
            s0,
            services,
            state,
        }
    }

    fn place(&self, n: u128) {
        let placement = Placement {
            tenant: TenantId::from_uuid(Uuid::from_u128(n)),
            org: OrgId::new(format!("org{n:04}")),
            short_id: format!("{n:012}"),
            shard: shard("s0"),
            epoch: PlacementEpoch(1),
            state: PlacementState::Active,
        };
        self.catalog.put_placement(placement.clone());
        self.directory.put_placement(placement);
    }

    /// The router; page tokens verify only on the router that signed them (a per-router key).
    fn app(&self) -> axum::Router {
        router_with_operator(
            health(),
            self.state.clone(),
            PageTokens::ephemeral(),
            Some(Arc::new(self.services.clone())),
        )
    }
}

fn health() -> ApiState {
    ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    }
}

struct Answer {
    status: StatusCode,
    body: Value,
    retry_after: Option<String>,
}

async fn call(app: axum::Router, method: Method, path: &str, token: Option<&str>) -> Answer {
    let mut request = Request::builder().method(method).uri(path);
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .map(|v| v.to_str().unwrap().to_owned());
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Answer {
        status,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        retry_after,
    }
}

async fn get(app: axum::Router, path: &str, token: &str) -> Answer {
    call(app, Method::GET, path, Some(token)).await
}

const ENDPOINTS: [&str; 7] = [
    "/v1/operator/overview",
    "/v1/operator/shards",
    "/v1/operator/tenants",
    "/v1/operator/moves",
    "/v1/operator/usage",
    "/v1/operator/usage/snapshots",
    "/v1/operator/jobs",
];

#[tokio::test]
async fn disabled_the_operator_paths_are_unknown() {
    let w = Fixture::new();
    let off = router(health(), w.state.clone());
    let answer = get(off, "/v1/operator/overview", OPERATOR).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert_eq!(answer.body["code"], "not_found");
}

#[tokio::test]
async fn an_operator_reads_every_endpoint() {
    let w = Fixture::new();
    w.place(1);
    for path in ENDPOINTS {
        let answer = get(w.app(), path, OPERATOR).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        assert!(answer.body["generatedAt"].is_string(), "{path}");
    }
    let detail = get(w.app(), "/v1/operator/tenants/org0001", OPERATOR).await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    assert_eq!(detail.body["shortId"], "000000000001");
}

#[tokio::test]
async fn unknown_ids_are_404_and_bad_parameters_400() {
    let w = Fixture::new();
    let unknown_move = format!("/v1/operator/moves/{}", Uuid::from_u128(9));
    let cases = [
        ("/v1/operator/tenants/nobody", StatusCode::NOT_FOUND),
        (unknown_move.as_str(), StatusCode::NOT_FOUND),
        ("/v1/operator/moves/not-a-uuid", StatusCode::BAD_REQUEST),
        ("/v1/operator/tenants?pageSize=0", StatusCode::BAD_REQUEST),
        ("/v1/operator/tenants?pageSize=501", StatusCode::BAD_REQUEST),
        ("/v1/operator/tenants?state=gone", StatusCode::BAD_REQUEST),
        (
            "/v1/operator/tenants?shard=NOT_A_SHARD",
            StatusCode::BAD_REQUEST,
        ),
        ("/v1/operator/moves?state=some", StatusCode::BAD_REQUEST),
        ("/v1/operator/usage?top=0", StatusCode::BAD_REQUEST),
        ("/v1/operator/usage?top=101", StatusCode::BAD_REQUEST),
        (
            "/v1/operator/usage/snapshots?org=nobody",
            StatusCode::NOT_FOUND,
        ),
        (
            "/v1/operator/usage/snapshots?from=14-12-2026",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/operator/usage/snapshots?from=2026-12-14&to=2026-12-01",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/operator/usage/snapshots?from=2025-01-01&to=2026-12-01",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/operator/usage/snapshots?pageSize=101",
            StatusCode::BAD_REQUEST,
        ),
        (
            "/v1/operator/tenants?pageToken=forged",
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (path, want) in cases {
        let answer = get(w.app(), path, OPERATOR).await;
        assert_eq!(answer.status, want, "{path}: {}", answer.body);
    }
}

#[tokio::test]
async fn the_api_is_read_only() {
    let w = Fixture::new();
    for method in [Method::POST, Method::PUT, Method::PATCH, Method::DELETE] {
        let answer = call(
            w.app(),
            method.clone(),
            "/v1/operator/moves",
            Some(OPERATOR),
        )
        .await;
        assert!(
            [StatusCode::METHOD_NOT_ALLOWED, StatusCode::NOT_FOUND].contains(&answer.status),
            "{method}: {}",
            answer.status
        );
    }
}

#[tokio::test]
async fn without_a_token_it_is_401() {
    let w = Fixture::new();
    let answer = call(w.app(), Method::GET, "/v1/operator/overview", None).await;
    assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn the_admin_scope_is_needed_first() {
    let w = Fixture::new();
    let answer = get(w.app(), "/v1/operator/overview", NO_ADMIN_SCOPE).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.body["code"], "insufficient_scope");
}

#[tokio::test]
async fn a_tenant_admin_granting_itself_the_permission_is_denied_and_audited() {
    let w = Fixture::new();
    let answer = get(w.app(), "/v1/operator/overview", ACME_ADMIN).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.body["code"], "forbidden");
    let denials = w.tenants.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].payload["needed"], "drive.operator.read");
    assert_eq!(denials[0].actor.as_ref().unwrap().as_str(), "mallory");
}

#[tokio::test]
async fn an_admin_of_the_operator_org_without_the_permission_is_denied() {
    let w = Fixture::new();
    let answer = get(w.app(), "/v1/operator/shards", OPS_ADMIN).await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.body["code"], "forbidden");
}

#[tokio::test]
async fn an_undecided_caller_is_503_with_retry_after() {
    let w = Fixture::new();
    let answer = get(w.app(), "/v1/operator/overview", NO_CLAIMS).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body["code"], "role_claims_missing");
    assert!(answer.retry_after.is_some());

    w.catalog.set_unavailable(true);
    let answer = get(w.app(), "/v1/operator/tenants", OPERATOR).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body["code"], "unavailable");
    assert!(answer.retry_after.is_some());
}

#[tokio::test]
async fn an_unreachable_request_limiter_is_503_with_retry_after() {
    let mut w = Fixture::new();
    w.services.limit = Some(OperatorLimit {
        limiter: Arc::new(DownLimiter),
        rate: Rate::per_minute(60),
    });
    let answer = get(w.app(), "/v1/operator/overview", OPERATOR).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body["code"], "unavailable");
    assert!(answer.retry_after.is_some());
}

#[tokio::test]
async fn a_denial_whose_audit_append_fails_is_503_with_retry_after() {
    let w = Fixture::new();
    w.tenants.uow.fail_next_commit();
    let answer = get(w.app(), "/v1/operator/overview", ACME_ADMIN).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body["code"], "unavailable");
    assert!(answer.retry_after.is_some());
}

/// A request limiter whose store does not answer, as an unreachable catalog would.
#[derive(Debug)]
struct DownLimiter;

#[async_trait::async_trait]
impl RateLimiter for DownLimiter {
    async fn acquire(&self, _: &RateKey, _: Rate) -> Result<Result<(), Duration>, AppError> {
        Err(AppError::unavailable("the catalog did not answer"))
    }

    async fn check(&self, _: &RateKey, _: Rate) -> Result<Result<(), Duration>, AppError> {
        Err(AppError::unavailable("the catalog did not answer"))
    }

    async fn release(&self, _: &RateKey, _: Rate) -> Result<(), AppError> {
        Err(AppError::unavailable("the catalog did not answer"))
    }
}

#[tokio::test]
async fn tenants_page_with_signed_tokens() {
    let w = Fixture::new();
    for n in 1..=250 {
        w.place(n);
    }
    let app = w.app();
    let mut seen = BTreeSet::new();
    let mut path = "/v1/operator/tenants?pageSize=100".to_owned();
    let mut pages = 0;
    loop {
        let answer = get(app.clone(), &path, OPERATOR).await;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        pages += 1;
        for t in answer.body["tenants"].as_array().unwrap() {
            assert!(seen.insert(t["tenantId"].as_str().unwrap().to_owned()));
        }
        match answer.body["nextPageToken"].as_str() {
            Some(token) => path = format!("/v1/operator/tenants?pageSize=100&pageToken={token}"),
            None => break,
        }
    }
    assert_eq!((pages, seen.len()), (3, 250));
}

#[tokio::test]
async fn a_page_token_is_bound_to_its_query() {
    let w = Fixture::new();
    for n in 1..=3 {
        w.place(n);
    }
    let app = w.app();
    let first = get(app.clone(), "/v1/operator/tenants?pageSize=1", OPERATOR).await;
    let token = first.body["nextPageToken"].as_str().unwrap();
    let same = format!("/v1/operator/tenants?pageSize=1&pageToken={token}");
    assert_eq!(
        get(app.clone(), &same, OPERATOR).await.status,
        StatusCode::OK
    );
    let other = format!("/v1/operator/tenants?pageSize=1&state=active&pageToken={token}");
    let answer = get(app, &other, OPERATOR).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn the_request_limit_is_429_with_retry_after() {
    let mut w = Fixture::new();
    w.services.limit = Some(OperatorLimit {
        limiter: Arc::new(FakeRateLimiter::new(Arc::new(FakeClock::default()))),
        rate: Rate::per_minute(2),
    });
    let app = w.app();
    for _ in 0..2 {
        let answer = get(app.clone(), "/v1/operator/shards", OPERATOR).await;
        assert_eq!(answer.status, StatusCode::OK);
    }
    let answer = get(app, "/v1/operator/shards", OPERATOR).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(answer.body["code"], "rate_limited");
    assert!(answer.retry_after.is_some());
}

#[tokio::test]
async fn two_consoles_cost_one_fan_out() {
    let mut w = Fixture::new();
    w.services.cache = AnswerCache::new(Duration::from_secs(5));
    let app = w.app();
    let (a, b) = tokio::join!(
        get(app.clone(), "/v1/operator/overview", OPERATOR),
        get(app.clone(), "/v1/operator/overview", OPERATOR),
    );
    assert_eq!((a.status, b.status), (StatusCode::OK, StatusCode::OK));
    assert_eq!(w.s0.calls(), 3, "jobs, audit and usage, once each");
}

#[tokio::test]
async fn me_lists_the_install_permission_of_an_operator_only() {
    let w = Fixture::new();
    let operator = get(w.app(), "/v1/me", OPERATOR).await;
    assert_eq!(
        operator.body["installPermissions"],
        serde_json::json!(["drive.operator.read"])
    );
    let tenant_admin = get(w.app(), "/v1/me", ACME_ADMIN).await;
    assert_eq!(tenant_admin.status, StatusCode::OK);
    assert_eq!(
        tenant_admin.body["installPermissions"],
        serde_json::json!([])
    );
}

/// Only the binary's operator commands may build an operator context without a request.
#[test]
fn no_interface_code_builds_a_trusted_operator_context() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(!text.contains("trusted_host"), "{}", path.display());
            }
        }
    }
}

// --- moves and tenant content on the wire ---------------------------------------------------

/// A string seeded into every tenant-content field the ports carry (K14).
const MARKER: &str = "MARKER-91bd-tenant-content";

/// An online move of tenant 1 in `catching_up`, its raw records holding `marker`.
fn catching_up(marker: &str) -> TenantMove {
    let at = OffsetDateTime::UNIX_EPOCH;
    TenantMove {
        id: MoveId(Uuid::from_u128(7)),
        tenant: TenantId::from_uuid(Uuid::from_u128(1)),
        from: shard("s0"),
        to: shard("s0"),
        from_epoch: PlacementEpoch(1),
        mode: MoveMode::Online,
        verify_mode: VerifyMode::Incremental,
        step: MoveStep::CatchingUp,
        force: false,
        estimate_seconds: Some(30),
        fenced_at: None,
        verification: Some(serde_json::json!({"tables": [
            {"table": marker, "matches": true},
            {"table": "nodes", "matches": false, "digest": marker},
        ]})),
        replication: Some(serde_json::json!({
            "name": marker, "sync_restarts": 2,
            "pass1": {"chunks": 17, "table": marker, "after": {"id": marker}},
        })),
        fence_attempts: 0,
        error: None,
        abort_requested: false,
        lease_owner: Some(format!("node-{marker}")),
        started_by: "cli:ops".into(),
        started_at: at,
        step_started_at: at,
        run_after: None,
        finished_at: None,
    }
}

#[tokio::test]
async fn an_online_move_and_its_detail_on_the_wire() {
    let w = Fixture::new();
    w.place(1);
    w.catalog.put_move(catching_up("rd_move_slot"));
    let list = get(w.app(), "/v1/operator/moves?state=all", OPERATOR).await;
    assert_eq!(list.status, StatusCode::OK, "{}", list.body);
    let listed = &list.body["moves"][0];
    let steps: Vec<String> = MoveStep::sequence(MoveMode::Online)
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(listed["steps"], serde_json::json!(steps));
    let index = steps.iter().position(|s| s == "catching_up").unwrap();
    assert_eq!(listed["step"], "catching_up");
    assert_eq!(listed["stepIndex"], index);
    assert_eq!(
        (listed["mode"].clone(), listed["orgId"].clone()),
        ("online".into(), "org0001".into())
    );

    let path = format!("/v1/operator/moves/{}", Uuid::from_u128(7));
    let detail = get(w.app(), &path, OPERATOR).await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    assert_eq!(detail.body["move"]["stepIndex"], index);
    assert_eq!(
        detail.body["verification"],
        serde_json::json!({"tablesChecked": 2, "tablesDiffering": 1})
    );
    assert_eq!(detail.body["syncRestarts"], 2);
    assert_eq!(detail.body["pass1Chunks"], 17);
    assert_eq!(detail.body["leaseHeld"], true);
    let wire = detail.body.to_string();
    for raw in [
        "rd_move_slot",
        "node-",
        "\"after\"",
        "\"replication\"",
        "\"tables\"",
    ] {
        assert!(!wire.contains(raw), "{raw} in {wire}");
    }
}

/// Every endpoint's JSON body, with the marker in every tenant-content field of the fakes:
/// routing keys, a move's lease owner and raw records, and an audit failure reason.
#[tokio::test]
async fn no_operator_body_carries_seeded_tenant_content() {
    let w = Fixture::new();
    w.place(1);
    for kind in RoutingKeyKind::ALL {
        w.catalog.put_route(RouteKey {
            kind: *kind,
            key: MARKER.into(),
            tenant: TenantId::from_uuid(Uuid::from_u128(1)),
        });
    }
    w.catalog.put_move(catching_up(MARKER));
    w.s0.put_audit(AuditState {
        tenant: TenantId::from_uuid(Uuid::from_u128(1)),
        org: OrgId::new("org0001"),
        head_seq: Some(3),
        verified_seq: 2,
        verified_at: None,
        status: Some("failed".into()),
        failed_seq: Some(3),
        failure_reason: Some(MARKER.into()),
    });
    let move_path = format!("/v1/operator/moves/{}", Uuid::from_u128(7));
    let paths = [
        "/v1/operator/overview",
        "/v1/operator/shards",
        "/v1/operator/tenants",
        "/v1/operator/tenants/org0001",
        "/v1/operator/moves?state=all",
        move_path.as_str(),
        "/v1/operator/usage",
        "/v1/operator/jobs",
    ];
    for path in paths {
        let answer = get(w.app(), path, OPERATOR).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}: {}", answer.body);
        let wire = answer.body.to_string();
        assert!(!wire.contains(MARKER), "{path}: {wire}");
    }
}

// Quotas and usage metering (task 4.9).

fn snapshot(n: u128, day: u8) -> UsageSnapshotRow {
    UsageSnapshotRow {
        tenant: TenantId::from_uuid(Uuid::from_u128(n)),
        org: OrgId::new(format!("org{n:04}")),
        day: time::Date::from_calendar_date(2026, time::Month::December, day).unwrap(),
        logical_bytes: 400,
        peak_bytes: 450,
        reserved_bytes: 10,
        physical_bytes: 250,
        versions: 7,
        plan: Some(PlanName::parse("pro").unwrap()),
        limit_bytes: Some(1000),
        taken_at: OffsetDateTime::UNIX_EPOCH,
    }
}

#[tokio::test]
async fn tenants_show_logical_and_physical_bytes_plan_and_level() {
    let w = Fixture::new();
    w.place(1);
    w.s0.put_usage(TenantUsage {
        tenant: TenantId::from_uuid(Uuid::from_u128(1)),
        org: OrgId::new("org0001"),
        residency: rustdrive_domain::shard::Residency::Active,
        blobs: 2,
        bytes: 250,
        quota_bytes: Some(1000),
        quota: QuotaFigures {
            logical_bytes: 400,
            plan: Some(PlanName::parse("pro").unwrap()),
            plan_status: Some(PlanStatus::Entitled),
            level: Level::from_percent(80),
        },
    });
    let detail = get(w.app(), "/v1/operator/tenants/org0001", OPERATOR).await;
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    let b = &detail.body;
    assert_eq!(
        (b["bytes"].as_u64(), b["logicalBytes"].as_u64()),
        (Some(250), Some(400))
    );
    assert_eq!(
        (b["quotaBytes"].as_u64(), b["limitBytes"].as_u64()),
        (Some(1000), Some(1000))
    );
    assert_eq!(
        (b["plan"].as_str(), b["planStatus"].as_str()),
        (Some("pro"), Some("entitled"))
    );
    assert_eq!(b["level"], 80);
    let page = get(w.app(), "/v1/operator/tenants", OPERATOR).await;
    assert_eq!(page.body["tenants"][0]["logicalBytes"], 400);
    let usage = get(w.app(), "/v1/operator/usage", OPERATOR).await;
    assert_eq!(usage.body["top"][0]["logicalBytes"], 400);
    assert_eq!(usage.body["top"][0]["planStatus"], "entitled");
}

#[tokio::test]
async fn snapshots_carry_physical_bytes_and_page_by_tenant() {
    let w = Fixture::new();
    for n in 1..=3 {
        w.place(n);
        w.s0.put_snapshot(snapshot(n, 13));
        w.s0.put_snapshot(snapshot(n, 14));
    }
    let path = "/v1/operator/usage/snapshots?from=2026-12-13&to=2026-12-14&pageSize=2";
    let app = w.app();
    let first = get(app.clone(), path, OPERATOR).await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    let rows = first.body["snapshots"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "two tenants, two days each");
    assert_eq!(rows[0]["orgId"], "org0001");
    assert_eq!(rows[0]["day"], "2026-12-13");
    assert_eq!(rows[0]["physicalBytes"], 250);
    assert_eq!(rows[0]["usedBytes"], 400);
    assert_eq!(rows[0]["shard"], "s0");
    let token = first.body["nextPageToken"].as_str().unwrap();
    let next = get(app, &format!("{path}&pageToken={token}"), OPERATOR).await;
    assert_eq!(next.status, StatusCode::OK, "{}", next.body);
    assert_eq!(next.body["snapshots"].as_array().unwrap().len(), 2);
    assert!(next.body.get("nextPageToken").is_none());

    let one = "/v1/operator/usage/snapshots?org=org0002&from=2026-12-14&to=2026-12-14";
    let only = get(w.app(), one, OPERATOR).await;
    assert_eq!(only.body["snapshots"].as_array().unwrap().len(), 1);
    assert_eq!(only.body["snapshots"][0]["orgId"], "org0002");
}

#[tokio::test]
async fn snapshots_name_a_shard_that_fails_and_refuse_a_tenant_admin() {
    let w = Fixture::new();
    w.place(1);
    w.s0.put_snapshot(snapshot(1, 14));
    w.s0.set_mode(rustdrive_application::fakes::ShardMode::Fail);
    let path = "/v1/operator/usage/snapshots?from=2026-12-14&to=2026-12-14";
    let partial = get(w.app(), path, OPERATOR).await;
    assert_eq!(partial.status, StatusCode::OK, "{}", partial.body);
    assert_eq!(partial.body["snapshots"].as_array().unwrap().len(), 0);
    assert_eq!(partial.body["shardsFailed"][0]["shard"], "s0");

    let denied = get(w.app(), path, ACME_ADMIN).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert_eq!(denied.body["code"], "forbidden");
    assert!(denied.body.get("snapshots").is_none());
}
