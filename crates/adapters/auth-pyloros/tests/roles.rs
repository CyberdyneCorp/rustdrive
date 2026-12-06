//! The Pyloros role directory against a scripted stand-in for Pyloros' role read (token scope,
//! request shape, organization selection, failing closed), and against a running Pyloros when
//! one is configured.
//!
//! The live test is skipped unless `RUSTDRIVE_TEST_PYLOROS_URL`,
//! `RUSTDRIVE_TEST_PYLOROS_CLIENT_ID` and `RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET` (a client with
//! `roles:read`, such as `rustdrive-service`) are set. With `RUSTDRIVE_TEST_PYLOROS_ROLE_USER`
//! and `RUSTDRIVE_TEST_PYLOROS_ROLE_ORG` it also expects that user to hold a product role in
//! that organization (the dev seed's member does).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rustdrive_application::fakes::FakeWorld;
use rustdrive_application::ports::RoleDirectory;
use rustdrive_application::{ErrorCode, UnitOfWork};
use rustdrive_auth_pyloros::{PylorosRoleDirectory, PylorosRolesConfig};
use rustdrive_domain::{OrgId, Role, SubjectId, TenantId};
use secrecy::SecretString;
use serde_json::{Value, json};
use uuid::Uuid;

const USER: Uuid = Uuid::from_u128(0x5);

#[derive(Default)]
struct Pyloros {
    tokens_issued: AtomicUsize,
    /// The token the API answers 401 to once.
    reject_first: Mutex<bool>,
    reply: Mutex<Option<(u16, Value)>>,
    delay: Mutex<Duration>,
    /// Path and bearer token of every role read.
    reads: Mutex<Vec<(String, String)>>,
}

async fn token(State(p): State<Arc<Pyloros>>, body: String) -> Response {
    assert!(body.contains("scope=roles%3Aread"), "{body}");
    assert!(!body.contains("rebac"), "only roles:read: {body}");
    let n = p.tokens_issued.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({"access_token": format!("t{n}"), "expires_in": 300})).into_response()
}

async fn roles(
    State(p): State<Arc<Pyloros>>,
    Path(user): Path<String>,
    headers: HeaderMap,
) -> Response {
    let bearer = headers["authorization"].to_str().unwrap().to_owned();
    p.reads
        .lock()
        .unwrap()
        .push((format!("/api/v1/users/{user}/roles"), bearer));
    let delay = *p.delay.lock().unwrap();
    tokio::time::sleep(delay).await;
    if std::mem::take(&mut *p.reject_first.lock().unwrap()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (status, body) = p.reply.lock().unwrap().clone().unwrap();
    (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
}

struct Setup {
    pyloros: Arc<Pyloros>,
    directory: PylorosRoleDirectory,
    tenant: TenantId,
    org: OrgId,
}

async fn setup() -> Setup {
    let pyloros = Arc::new(Pyloros::default());
    let app = Router::new()
        .route("/api/v1/auth/oauth2/token", post(token))
        .route("/api/v1/users/{user}/roles", get(roles))
        .with_state(pyloros.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let world = FakeWorld::new();
    let tenant = world.tenant();
    let org = tenant_org(&*world.uow, tenant).await;
    let mut config = PylorosRolesConfig::new(
        &format!("http://{addr}/"),
        "rustdrive-service",
        SecretString::from("s3cret"),
    );
    config.request_timeout = Duration::from_millis(300);
    let directory = PylorosRoleDirectory::new(config, world.uow.clone()).unwrap();
    Setup {
        pyloros,
        directory,
        tenant,
        org,
    }
}

async fn tenant_org(uow: &dyn UnitOfWork, tenant: TenantId) -> OrgId {
    let mut tx = uow.begin().await.unwrap();
    tx.tenants().get(tenant).await.unwrap().unwrap().org
}

impl Setup {
    fn answer(&self, status: u16, body: Value) {
        *self.pyloros.reply.lock().unwrap() = Some((status, body));
    }

    async fn roles(&self) -> Result<Vec<Role>, ErrorCode> {
        self.directory
            .roles_of(self.tenant, &SubjectId::new(USER.to_string()))
            .await
            .map(|g| g.roles.into_iter().collect())
            .map_err(|e| e.code())
    }
}

#[tokio::test]
async fn the_tenants_organization_roles_are_read_with_a_roles_read_token() {
    let s = setup().await;
    let org = s.org.as_str();
    s.answer(
        200,
        json!({"user_id": USER, "roles": ["guest"], "org_roles": {org: ["admin"], "other": ["member"]}}),
    );
    assert_eq!(s.roles().await, Ok(vec![Role::Admin]));
    let reads = s.pyloros.reads.lock().unwrap().clone();
    assert_eq!(
        reads,
        [(
            format!("/api/v1/users/{USER}/roles"),
            "Bearer t1".to_owned()
        )]
    );
    assert_eq!(s.roles().await, Ok(vec![Role::Admin]));
    assert_eq!(
        s.pyloros.tokens_issued.load(Ordering::SeqCst),
        1,
        "token reused"
    );
}

#[tokio::test]
async fn global_roles_grant_nothing_without_an_organization_entry() {
    let s = setup().await;
    s.answer(200, json!({"user_id": USER, "roles": ["admin"]}));
    assert_eq!(s.roles().await, Ok(vec![]));
    // Removed from the tenant's organization, still a member elsewhere.
    s.answer(
        200,
        json!({"user_id": USER, "roles": ["admin"], "org_roles": {"other": ["member"]}}),
    );
    assert_eq!(s.roles().await, Ok(vec![]));
}

#[tokio::test]
async fn unknown_users_and_non_uuid_subjects_have_no_roles() {
    let s = setup().await;
    s.answer(404, json!({"detail": "User not found"}));
    assert_eq!(s.roles().await, Ok(vec![]));
    let grant = s
        .directory
        .roles_of(s.tenant, &SubjectId::new("not-a-uuid"))
        .await
        .unwrap();
    assert!(grant.roles.is_empty());
    assert_eq!(
        s.pyloros.reads.lock().unwrap().len(),
        1,
        "no request for it"
    );
}

#[tokio::test]
async fn outages_and_refusals_are_unavailable_never_no_roles() {
    let s = setup().await;
    for status in [500, 503, 403, 429] {
        s.answer(status, json!({"detail": "no"}));
        assert_eq!(s.roles().await, Err(ErrorCode::Unavailable), "{status}");
    }
    s.answer(200, json!("not an object"));
    assert_eq!(s.roles().await, Err(ErrorCode::Unavailable), "garbage");
    s.answer(200, json!({"org_roles": {s.org.as_str(): ["member"]}}));
    *s.pyloros.delay.lock().unwrap() = Duration::from_secs(2);
    assert_eq!(s.roles().await, Err(ErrorCode::Unavailable), "timeout");
}

#[tokio::test]
async fn a_rejected_token_is_replaced_once() {
    let s = setup().await;
    s.answer(200, json!({"org_roles": {s.org.as_str(): ["member"]}}));
    *s.pyloros.reject_first.lock().unwrap() = true;
    assert_eq!(s.roles().await, Ok(vec![Role::Member]));
    let bearers: Vec<String> = s
        .pyloros
        .reads
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(bearers, ["Bearer t1", "Bearer t2"]);
}

#[tokio::test]
async fn an_unreachable_pyloros_is_unavailable() {
    let world = FakeWorld::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let config = PylorosRolesConfig::new(
        &format!("http://{addr}"),
        "rustdrive-service",
        SecretString::from("s"),
    );
    let directory = PylorosRoleDirectory::new(config, world.uow.clone()).unwrap();
    let err = directory
        .roles_of(world.tenant(), &SubjectId::new(USER.to_string()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

#[tokio::test]
async fn live_role_read() {
    let (Some(url), Some(client), Some(secret)) = (
        env("RUSTDRIVE_TEST_PYLOROS_URL"),
        env("RUSTDRIVE_TEST_PYLOROS_CLIENT_ID"),
        env("RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET"),
    ) else {
        eprintln!("skipped: set RUSTDRIVE_TEST_PYLOROS_{{URL,CLIENT_ID,CLIENT_SECRET}}");
        return;
    };
    let world = FakeWorld::new();
    let org = env("RUSTDRIVE_TEST_PYLOROS_ROLE_ORG");
    if let Some(org) = &org {
        let shared = world.uow.shared_state();
        let mut state = shared.lock().await;
        let tenant = state.tenants.tenants.get_mut(&world.tenant()).unwrap();
        tenant.org = OrgId::new(org.as_str());
    }
    let mut config = PylorosRolesConfig::new(&url, &client, SecretString::from(secret));
    config.request_timeout = Duration::from_secs(5);
    let directory = PylorosRoleDirectory::new(config, world.uow.clone()).unwrap();

    let nobody = SubjectId::new(Uuid::from_u128(0xDEAD_BEEF).to_string());
    let grant = directory.roles_of(world.tenant(), &nobody).await.unwrap();
    assert!(grant.roles.is_empty(), "an unknown user has no roles");

    if let (Some(user), Some(_)) = (env("RUSTDRIVE_TEST_PYLOROS_ROLE_USER"), org) {
        let grant = directory
            .roles_of(world.tenant(), &SubjectId::new(user))
            .await
            .unwrap();
        assert!(!grant.roles.is_empty(), "the seeded user holds a role");
    }
}
