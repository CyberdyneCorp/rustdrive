//! Access keys and app passwords over HTTP (task 1.4; access-keys spec, decision C16 of
//! D-4a.6): the secret is in the create response only, listings carry none, guests hold no
//! credential, a scope root the caller cannot read is 404, and only the owner (or a tenant
//! admin) revokes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::usecases::download::testing::{provision_keys, seed_file};
use rustdrive_domain::{Node, Role};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const ADMIN: &str = "admin-token";
const GUEST: &str = "guest-token";
const NONE: [String; 0] = [];

/// Alice's drive with `report.txt`; Bob has a drive of his own Alice cannot read.
struct Api {
    app: axum::Router,
    alice_root: Node,
    bob_root: Node,
    file: Node,
}

async fn api() -> Api {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut guest = world.ctx("gina");
    guest.roles = [Role::Guest].into();
    guest.permissions = rustdrive_application::auth::roles::permissions_for(&guest.roles);
    auth.insert(GUEST, guest);
    let (_, alice_root) = world.personal_drive("alice").await;
    let (_, bob_root) = world.personal_drive("bob").await;
    let file = seed_file(&world, &alice_root, "report.txt", &[b"numbers"], 1024)
        .await
        .node;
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
        alice_root,
        bob_root,
        file,
    }
}

struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

impl Reply {
    fn code(&self) -> &str {
        self.body["code"].as_str().unwrap_or_default()
    }
}

impl Api {
    async fn call(&self, method: Method, path: &str, bearer: &str, body: Option<Value>) -> Reply {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {bearer}"));
        let req = match body {
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        }
    }

    async fn create(&self, bearer: &str, body: Value) -> Reply {
        self.call(Method::POST, "/v1/access-keys", bearer, Some(body))
            .await
    }

    /// Creates a key and returns its ID.
    async fn key(&self, bearer: &str, kind: &str) -> String {
        let reply = self
            .create(bearer, json!({"kind": kind, "label": "laptop"}))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        reply.body["key"]["id"].as_str().unwrap().to_owned()
    }

    async fn ids(&self, bearer: &str) -> Vec<String> {
        let reply = self
            .call(Method::GET, "/v1/access-keys", bearer, None)
            .await;
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        reply.body["keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k["id"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn revoke(&self, bearer: &str, id: &str) -> Reply {
        self.call(
            Method::DELETE,
            &format!("/v1/access-keys/{id}"),
            bearer,
            None,
        )
        .await
    }
}

#[tokio::test]
async fn create_returns_the_secret_once_and_listing_never_does() {
    let api = api().await;
    let body = json!({
        "kind": "s3",
        "label": "backup",
        "readOnly": true,
        "rootId": api.alice_root.id.to_string(),
        "expiresAt": "2999-01-01T00:00:00Z",
    });
    let created = api.create(ALICE, body).await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let secret = created.body["secret"].as_str().unwrap();
    assert_eq!(secret.len(), 40, "an S3 secret access key");
    assert_eq!(
        created.headers["cache-control"], "no-store",
        "no cache keeps it"
    );
    let key = &created.body["key"];
    let id = key["id"].as_str().unwrap();
    assert!(id.starts_with("RDK"), "{id}");
    assert_eq!(key["kind"], "s3");
    assert_eq!(key["readOnly"], true);
    assert_eq!(key["rootId"], json!(api.alice_root.id.to_string()));

    let list = api.call(Method::GET, "/v1/access-keys", ALICE, None).await;
    assert_eq!(list.status, StatusCode::OK);
    let text = list.body.to_string();
    assert!(text.contains(id));
    assert!(!text.contains(secret), "the secret is never listed");
    assert!(list.body["keys"][0].get("secret").is_none());
}

#[tokio::test]
async fn app_passwords_are_created_too() {
    let api = api().await;
    let created = api
        .create(ALICE, json!({"kind": "webdav", "label": "phone"}))
        .await;
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(created.body["key"]["kind"], "webdav");
    assert_eq!(created.body["secret"].as_str().unwrap().len(), 32);
}

#[tokio::test]
async fn a_guest_creates_nothing_but_lists_its_own() {
    let api = api().await;
    let reply = api.create(GUEST, json!({"kind": "s3", "label": "x"})).await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    assert_eq!(api.ids(GUEST).await, NONE);
}

#[tokio::test]
async fn the_scope_root_must_be_a_readable_live_folder() {
    let api = api().await;
    let unreadable = api
        .create(
            ALICE,
            json!({"kind": "s3", "label": "x", "rootId": api.bob_root.id.to_string()}),
        )
        .await;
    assert_eq!(
        unreadable.status,
        StatusCode::NOT_FOUND,
        "{}",
        unreadable.body
    );
    let unknown = api
        .create(
            ALICE,
            json!({"kind": "s3", "label": "x", "rootId": "00000000-0000-0000-0000-00000000beef"}),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert_eq!(unknown.code(), unreadable.code(), "indistinguishable");
    let file = api
        .create(
            ALICE,
            json!({"kind": "s3", "label": "x", "rootId": api.file.id.to_string()}),
        )
        .await;
    assert_eq!(file.status, StatusCode::BAD_REQUEST, "{}", file.body);
}

#[tokio::test]
async fn bad_labels_and_past_expiry_are_400() {
    let api = api().await;
    for body in [
        json!({"kind": "s3", "label": ""}),
        json!({"kind": "s3", "label": "x", "expiresAt": "2000-01-01T00:00:00Z"}),
    ] {
        let reply = api.create(ALICE, body.clone()).await;
        assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{body}");
    }
}

#[tokio::test]
async fn listings_are_the_callers_own() {
    let api = api().await;
    let alices = api.key(ALICE, "s3").await;
    let bobs = api.key(BOB, "webdav").await;
    assert_eq!(api.ids(ALICE).await, [alices]);
    assert_eq!(api.ids(BOB).await, [bobs]);
    assert_eq!(api.ids(ADMIN).await, NONE, "admins list their own too");
}

#[tokio::test]
async fn listings_page() {
    let api = api().await;
    for _ in 0..3 {
        api.key(ALICE, "webdav").await;
    }
    let first = api
        .call(Method::GET, "/v1/access-keys?pageSize=2", ALICE, None)
        .await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);
    assert_eq!(first.body["keys"].as_array().unwrap().len(), 2);
    let token = first.body["nextPageToken"].as_str().unwrap();
    let rest = api
        .call(
            Method::GET,
            &format!("/v1/access-keys?pageSize=2&pageToken={token}"),
            ALICE,
            None,
        )
        .await;
    assert_eq!(rest.status, StatusCode::OK, "{}", rest.body);
    assert_eq!(rest.body["keys"].as_array().unwrap().len(), 1);
    assert!(rest.body["nextPageToken"].is_null());
}

#[tokio::test]
async fn only_the_owner_or_an_admin_revokes() {
    let api = api().await;
    let id = api.key(ALICE, "s3").await;
    let theirs = api.revoke(BOB, &id).await;
    assert_eq!(theirs.status, StatusCode::NOT_FOUND, "{}", theirs.body);
    assert_eq!(
        api.ids(ALICE).await,
        std::slice::from_ref(&id),
        "still there"
    );

    assert_eq!(api.revoke(ALICE, &id).await.status, StatusCode::NO_CONTENT);
    assert_eq!(api.ids(ALICE).await, NONE);
    assert_eq!(api.revoke(ALICE, &id).await.status, StatusCode::NOT_FOUND);

    let other = api.key(ALICE, "webdav").await;
    assert_eq!(
        api.revoke(ADMIN, &other).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(api.ids(ALICE).await, NONE);
}

#[tokio::test]
async fn a_malformed_key_id_is_400() {
    let api = api().await;
    let reply = api.revoke(ALICE, "not-a-key").await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST, "{}", reply.body);
}
