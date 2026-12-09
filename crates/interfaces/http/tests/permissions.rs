//! Grants, ownership transfer, shared-with-me and groups over HTTP (W3-SHARING): status codes,
//! problem+json errors and the wire shapes. The rules are tested with the use cases; here the
//! graph is the fake one that mirrors the database (`TestAuthz::Rebac`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld, TestAuthz};
use rustdrive_domain::{EventKind, Permission};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const ADMIN: &str = "admin-token";
const OUTSIDER: &str = "other-tenant-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
}

async fn api() -> Api {
    let world = FakeWorld::with_authz(TestAuthz::Rebac);
    for who in ["alice", "bob", "carol", "root"] {
        world.join(who).await;
    }
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut outsider = world.admin_ctx("alice");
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
        if !status.is_success() {
            let content_type = res.headers()["content-type"].to_str().unwrap();
            assert_eq!(content_type, "application/problem+json");
        }
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Alice's folder `A` in her personal drive.
    async fn folder(&self) -> String {
        let (_, root) = self.world.personal_drive("alice").await;
        let (status, body) = self
            .call(
                Method::POST,
                "/v1/files",
                ALICE,
                Some(json!({"name": "A", "kind": "folder", "parentId": root.id.to_string()})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    async fn grant(&self, file: &str, subject: Value, role: &str) -> (StatusCode, Value) {
        let path = format!("/v1/files/{file}/permissions");
        let body = json!({"subject": subject, "role": role});
        self.call(Method::POST, &path, ALICE, Some(body)).await
    }
}

fn user(id: &str) -> Value {
    json!({"type": "user", "id": id})
}

#[tokio::test]
async fn a_grant_round_trips_over_http() {
    let api = api().await;
    let file = api.folder().await;
    let path = format!("/v1/files/{file}");
    let (status, _) = api.call(Method::GET, &path, BOB, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, grant) = api.grant(&file, user("bob"), "editor").await;
    assert_eq!(status, StatusCode::CREATED, "{grant}");
    assert_eq!(grant["subject"], user("bob"));
    assert_eq!(grant["role"], "editor");
    assert_eq!(grant["grantedBy"], "alice");
    assert!(grant.get("inheritedFrom").is_none());
    let (status, _) = api.call(Method::GET, &path, BOB, None).await;
    assert_eq!(status, StatusCode::OK);

    let one = format!("{path}/permissions/{}", grant["id"].as_str().unwrap());
    let (status, changed) = api
        .call(Method::PATCH, &one, ALICE, Some(json!({"role": "viewer"})))
        .await;
    assert_eq!(
        (status, &changed["role"]),
        (StatusCode::OK, &json!("viewer"))
    );
    let (status, list) = api
        .call(Method::GET, &format!("{path}/permissions"), BOB, None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["permissions"].as_array().unwrap().len(), 1);

    let (status, body) = api.call(Method::DELETE, &one, BOB, None).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a viewer cannot revoke: {body}"
    );
    let (status, _) = api.call(Method::DELETE, &one, ALICE, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api.call(Method::GET, &path, BOB, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let kinds = (
        api.world
            .uow
            .events_of(EventKind::PermissionAdded)
            .await
            .len(),
        api.world
            .uow
            .events_of(EventKind::PermissionRemoved)
            .await
            .len(),
    );
    assert_eq!(kinds, (2, 1));
}

#[tokio::test]
async fn invalid_subjects_and_roles_are_422_and_duplicates_409() {
    let api = api().await;
    let file = api.folder().await;
    let cases = [
        (user("stranger"), "viewer", "invalid_subject"),
        (
            json!({"type": "group", "id": "not-a-uuid"}),
            "viewer",
            "invalid_subject",
        ),
        (
            json!({"type": "org", "id": "other-org"}),
            "viewer",
            "invalid_subject",
        ),
        (
            json!({"type": "org", "id": format!("org-{}", api.world.tenant())}),
            "editor",
            "invalid_role_for_subject",
        ),
    ];
    for (subject, role, code) in cases {
        let (status, body) = api.grant(&file, subject.clone(), role).await;
        assert_eq!(
            status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{subject}: {body}"
        );
        assert_eq!(body["code"], code, "{subject}");
    }
    let (status, _) = api.grant(&file, user("bob"), "viewer").await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = api.grant(&file, user("bob"), "editor").await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("conflict"))
    );
}

#[tokio::test]
async fn an_unreadable_node_is_404_whatever_the_body() {
    let api = api().await;
    let file = api.folder().await;
    let path = format!("/v1/files/{file}/permissions");
    let bad_group = json!({"subject": {"type": "group", "id": "x"}, "role": "viewer"});
    for token in [BOB, OUTSIDER] {
        let (status, body) = api
            .call(Method::POST, &path, token, Some(bad_group.clone()))
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        let (status, _) = api.call(Method::GET, &path, token, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn the_last_owner_is_409_and_a_transfer_keeps_the_previous_owner_as_editor() {
    let api = api().await;
    let file = api.folder().await;
    let path = format!("/v1/files/{file}");

    let (status, owner) = api
        .call(
            Method::POST,
            &format!("{path}/transfer-ownership"),
            ALICE,
            Some(json!({"newOwner": "bob"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{owner}");
    assert_eq!(
        (&owner["subject"], &owner["role"]),
        (&user("bob"), &json!("owner"))
    );
    let (_, list) = api
        .call(Method::GET, &format!("{path}/permissions"), BOB, None)
        .await;
    let roles: Vec<(&str, &str)> = list["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["subject"]["id"].as_str().unwrap(),
                p["role"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(roles.contains(&("alice", "editor")) && roles.contains(&("bob", "owner")));

    let one = format!("{path}/permissions/{}", owner["id"].as_str().unwrap());
    let (status, body) = api.call(Method::DELETE, &one, BOB, None).await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::CONFLICT, &json!("last_owner"))
    );
}

#[tokio::test]
async fn shared_with_me_pages_newest_first_with_signed_tokens() {
    let api = api().await;
    let (_, root) = api.world.personal_drive("alice").await;
    let mut ids = Vec::new();
    for name in ["one", "two", "three"] {
        let (_, body) = api
            .call(
                Method::POST,
                "/v1/files",
                ALICE,
                Some(json!({"name": name, "kind": "folder", "parentId": root.id.to_string()})),
            )
            .await;
        let id = body["id"].as_str().unwrap().to_owned();
        let (status, _) = api.grant(&id, user("bob"), "viewer").await;
        assert_eq!(status, StatusCode::CREATED);
        ids.push(id);
    }

    let (status, first) = api
        .call(Method::GET, "/v1/shared-with-me?pageSize=2", BOB, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let items = first["items"].as_array().unwrap();
    assert_eq!(items[0]["file"]["id"], ids[2].as_str());
    assert_eq!(items[0]["via"], "user");
    assert_eq!(items[0]["role"], "viewer");
    assert_eq!(items[0]["sharedBy"], "alice");
    assert_eq!(first["truncated"], false);
    let token = first["nextPageToken"].as_str().unwrap();
    let (status, rest) = api
        .call(
            Method::GET,
            &format!("/v1/shared-with-me?pageSize=2&pageToken={token}"),
            BOB,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rest["items"][0]["file"]["id"], ids[0].as_str());
    assert!(rest.get("nextPageToken").is_none());

    let (status, body) = api
        .call(
            Method::GET,
            &format!("/v1/shared-with-me?pageToken={token}"),
            ALICE,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bound to bob: {body}");
}

#[tokio::test]
async fn groups_are_administered_by_admins_with_the_permission() {
    let api = api().await;
    let (status, body) = api.call(Method::GET, "/v1/admin/groups", BOB, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, group) = api
        .call(
            Method::POST,
            "/v1/admin/groups",
            ADMIN,
            Some(json!({"name": "Finance"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{group}");
    assert_eq!(
        (group["memberCount"].as_u64(), &group["createdBy"]),
        (Some(0), &json!("root"))
    );
    let (status, _) = api
        .call(
            Method::POST,
            "/v1/admin/groups",
            ADMIN,
            Some(json!({"name": "finance"})),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let path = format!("/v1/admin/groups/{}", group["id"].as_str().unwrap());
    for _ in 0..2 {
        let (status, member) = api
            .call(Method::PUT, &format!("{path}/members/bob"), ADMIN, None)
            .await;
        assert_eq!(
            (status, &member["subject"]),
            (StatusCode::OK, &json!("bob"))
        );
    }
    let (status, body) = api
        .call(
            Method::PUT,
            &format!("{path}/members/stranger"),
            ADMIN,
            None,
        )
        .await;
    assert_eq!(
        (status, &body["code"]),
        (StatusCode::UNPROCESSABLE_ENTITY, &json!("invalid_subject"))
    );
    let (_, members) = api
        .call(Method::GET, &format!("{path}/members"), ADMIN, None)
        .await;
    assert_eq!(members["members"].as_array().unwrap().len(), 1);
    let (_, list) = api.call(Method::GET, "/v1/admin/groups", ADMIN, None).await;
    assert_eq!(list["groups"][0]["memberCount"], 1);

    let file = api.folder().await;
    let (status, _) = api
        .grant(&file, json!({"type": "group", "id": group["id"]}), "viewer")
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = api
        .call(Method::GET, &format!("/v1/files/{file}"), BOB, None)
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = api
        .call(Method::DELETE, &format!("{path}/members/bob"), ADMIN, None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api
        .call(Method::GET, &format!("/v1/files/{file}"), BOB, None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = api.call(Method::DELETE, &path, ADMIN, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api.call(Method::DELETE, &path, OUTSIDER, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(Permission::ALL.contains(&Permission::AdminGroups));
}
