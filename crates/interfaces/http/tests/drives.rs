//! `/v1/drives`: shared drives gated on `drive.create_shared`, membership managed by organizers,
//! 404 for drives the caller cannot read and 403 for ones they cannot manage (decision A15).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::{EventKind, Role};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const GUEST: &str = "guest-token";
const OUTSIDER: &str = "other-tenant-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
}

fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    let mut guest = world.ctx("gina");
    guest.roles = [Role::Guest].into();
    guest.permissions.clear();
    auth.insert(GUEST, guest);
    let mut outsider = world.ctx("alice");
    outsider.tenant = world.other_tenant();
    auth.insert(OUTSIDER, outsider);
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
        world,
        app: router(health, state),
    }
}

impl Api {
    async fn call(
        &self,
        method: Method,
        path: &str,
        token: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"));
        let req = match body {
            Some(b) => builder
                .header("content-type", "application/json")
                .body(Body::from(b.to_string())),
            None => builder.body(Body::empty()),
        }
        .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn create_team(&self) -> String {
        let (status, body) = self
            .call(
                Method::POST,
                "/v1/drives",
                ALICE,
                Some(json!({"name": "Team"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    async fn denials(&self) -> usize {
        self.world.uow.events_of(EventKind::AuthzDenied).await.len()
    }
}

#[tokio::test]
async fn a_member_creates_a_shared_drive_and_organizes_it() {
    let api = api();
    let (status, body) = api
        .call(
            Method::POST,
            "/v1/drives",
            ALICE,
            Some(json!({"name": "Team"})),
        )
        .await;

    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["kind"], "shared");
    assert_eq!(body["access"], "manage");
    assert_eq!(body["name"], "Team");
    assert!(body["rootId"].is_string());
    assert!(body.get("owner").is_none_or(Value::is_null));
}

#[tokio::test]
async fn creating_a_shared_drive_without_permission_is_403_and_creates_nothing() {
    let api = api();
    let (status, body) = api
        .call(
            Method::POST,
            "/v1/drives",
            GUEST,
            Some(json!({"name": "Team"})),
        )
        .await;

    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
    assert!(api.world.uow.state().await.drives.drives.is_empty());
    assert_eq!(api.denials().await, 1);
}

#[tokio::test]
async fn an_invalid_name_is_400() {
    let api = api();
    let (status, body) = api
        .call(Method::POST, "/v1/drives", ALICE, Some(json!({"name": ""})))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn listing_returns_the_personal_drive_and_joined_shared_drives() {
    let api = api();
    let (personal, _) = api.world.personal_drive("alice").await;
    api.world.personal_drive("bob").await;
    let team = api.create_team().await;

    let (status, body) = api.call(Method::GET, "/v1/drives", ALICE, None).await;

    assert_eq!(status, StatusCode::OK);
    let drives = body["drives"].as_array().unwrap();
    assert_eq!(drives.len(), 2);
    assert_eq!(drives[0]["id"], personal.id.to_string());
    assert_eq!(drives[0]["kind"], "personal");
    assert_eq!(drives[0]["owner"], "alice");
    assert_eq!(drives[1]["id"], team);
    let (_, bobs) = api.call(Method::GET, "/v1/drives", BOB, None).await;
    assert_eq!(bobs["drives"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn another_users_drive_is_404_and_audited() {
    let api = api();
    let (personal, _) = api.world.personal_drive("alice").await;
    let path = format!("/v1/drives/{}", personal.id);

    let (status, body) = api.call(Method::GET, &path, BOB, None).await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    assert_eq!(api.denials().await, 1);
}

#[tokio::test]
async fn another_tenants_drive_is_404_and_audited_in_the_callers_tenant() {
    let api = api();
    let team = api.create_team().await;
    let path = format!("/v1/drives/{team}");

    let (status, _) = api.call(Method::GET, &path, OUTSIDER, None).await;
    let (members, _) = api
        .call(Method::GET, &format!("{path}/members"), OUTSIDER, None)
        .await;

    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(members, StatusCode::NOT_FOUND);
    let events = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| e.tenant == api.world.other_tenant()));
}

#[tokio::test]
async fn organizers_manage_members() {
    let api = api();
    let team = api.create_team().await;
    let members = format!("/v1/drives/{team}/members");

    let (status, body) = api
        .call(
            Method::PUT,
            &format!("{members}/bob"),
            ALICE,
            Some(json!({"role": "member"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["subject"], "bob");
    assert_eq!(body["role"], "member");
    assert_eq!(body["addedBy"], "alice");

    let (status, body) = api
        .call(Method::GET, &format!("/v1/drives/{team}"), BOB, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["access"], "write");

    let (status, body) = api
        .call(Method::GET, &format!("{members}?pageSize=1"), BOB, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["members"][0]["subject"], "alice");
    let token = body["nextPageToken"].as_str().unwrap();
    let (_, body) = api
        .call(
            Method::GET,
            &format!("{members}?pageSize=1&pageToken={token}"),
            BOB,
            None,
        )
        .await;
    assert_eq!(body["members"][0]["subject"], "bob");
    assert!(body.get("nextPageToken").is_none());

    let (status, _) = api
        .call(Method::DELETE, &format!("{members}/bob"), ALICE, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api
        .call(Method::GET, &format!("/v1/drives/{team}"), BOB, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn members_cannot_manage_and_get_403() {
    let api = api();
    let team = api.create_team().await;
    let members = format!("/v1/drives/{team}/members");
    api.call(
        Method::PUT,
        &format!("{members}/bob"),
        ALICE,
        Some(json!({"role": "member"})),
    )
    .await;

    let (put, body) = api
        .call(
            Method::PUT,
            &format!("{members}/eve"),
            BOB,
            Some(json!({"role": "organizer"})),
        )
        .await;
    let (rename, _) = api
        .call(
            Method::PATCH,
            &format!("/v1/drives/{team}"),
            BOB,
            Some(json!({"name": "Mine"})),
        )
        .await;
    let (delete, _) = api
        .call(Method::DELETE, &format!("{members}/alice"), BOB, None)
        .await;

    assert_eq!(put, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
    assert_eq!(rename, StatusCode::FORBIDDEN);
    assert_eq!(delete, StatusCode::FORBIDDEN);
    assert_eq!(api.denials().await, 3);
}

#[tokio::test]
async fn organizers_rename_and_the_last_organizer_cannot_leave() {
    let api = api();
    let team = api.create_team().await;
    let path = format!("/v1/drives/{team}");

    let (status, body) = api
        .call(Method::PATCH, &path, ALICE, Some(json!({"name": "Ops"})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "Ops");

    let (status, body) = api
        .call(
            Method::DELETE,
            &format!("{path}/members/alice"),
            ALICE,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn a_malformed_drive_id_is_400() {
    let api = api();
    let (status, _) = api
        .call(Method::GET, "/v1/drives/not-a-uuid", ALICE, None)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_member_page_token_only_continues_its_own_drive() {
    let api = api();
    let team = api.create_team().await;
    let other = api.create_team().await;
    let (_, body) = api
        .call(
            Method::PUT,
            &format!("/v1/drives/{team}/members/bob"),
            ALICE,
            Some(json!({"role": "member"})),
        )
        .await;
    assert_eq!(body["subject"], "bob");
    let (_, body) = api
        .call(
            Method::GET,
            &format!("/v1/drives/{team}/members?pageSize=1"),
            ALICE,
            None,
        )
        .await;
    let token = body["nextPageToken"].as_str().unwrap();

    let elsewhere = format!("/v1/drives/{other}/members?pageSize=1&pageToken={token}");
    let (status, body) = api.call(Method::GET, &elsewhere, ALICE, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "invalid_request");

    let forged = format!("/v1/drives/{team}/members?pageSize=1&pageToken=alice");
    let (status, _) = api.call(Method::GET, &forged, ALICE, None).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a bare repository cursor is refused"
    );
}
