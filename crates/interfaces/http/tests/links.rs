//! Share links over HTTP: management (`/v1/files/{id}/links`, `/v1/links/{id}`) and the public
//! routes (`/v1/s/{token}`), over the in-memory fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::Clock;
use rustdrive_application::usecases::download::testing::seed_file;
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_domain::{Access, Node};
use rustdrive_http::client_ip::{self, parse_proxy};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const VIC: &str = "vic-token";
const PROXY: &str = "10.0.0.1:443";

/// Alice's `root/A/{B, report.txt}` and `root/S`; Vic may only read Alice's drive.
struct Api {
    world: FakeWorld,
    app: axum::Router,
    a: Node,
    b: Node,
    report: Node,
    sibling: Node,
}

async fn api() -> Api {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(VIC, world.ctx("vic"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let (drive, root) = world.personal_drive("alice").await;
    world.authz.grant_drive("vic", drive.id, Access::Read);
    let a = folder(&world, &root, "A").await;
    let b = folder(&world, &a, "B").await;
    let sibling = folder(&world, &root, "S").await;
    let report = seed_file(&world, &a, "report.txt", &[b"quarterly numbers"], 1024)
        .await
        .node;
    let trusted = vec![parse_proxy("10.0.0.0/8").unwrap()];
    Api {
        app: client_ip::layer(router(health, state), trusted),
        world,
        a,
        b,
        report,
        sibling,
    }
}

async fn folder(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    let cmd = CreateFolder {
        parent: parent.id,
        name: name.into(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Api {
    async fn send(&self, req: Request<Body>) -> Reply {
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
        Reply {
            status,
            headers,
            body,
        }
    }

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
        self.send(req.unwrap()).await
    }

    async fn create(&self, node: &Node, body: Value) -> Value {
        let path = format!("/v1/files/{}/links", node.id);
        let reply = self.call(Method::POST, &path, ALICE, Some(body)).await;
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.text());
        reply.json()
    }

    /// An anonymous request through a trusted proxy for client `client`.
    async fn public(&self, path: &str, client: &str, headers: &[(&str, &str)]) -> Reply {
        let mut req = Request::get(path).header("x-forwarded-for", client);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        let mut req = req.body(Body::empty()).unwrap();
        let peer: SocketAddr = PROXY.parse().unwrap();
        req.extensions_mut().insert(ConnectInfo(peer));
        self.send(req).await
    }

    async fn open(&self, token: &str, query: &str) -> Reply {
        let path = format!("/v1/s/{token}{query}");
        self.public(&path, "198.51.100.1", &[]).await
    }
}

fn token(created: &Value) -> String {
    created["token"].as_str().unwrap().to_owned()
}

fn assert_problem(reply: &Reply, status: StatusCode, code: &str) {
    assert_eq!(reply.status, status, "{}", reply.text());
    assert_eq!(
        reply.headers["content-type"],
        "application/problem+json",
        "{}",
        reply.text()
    );
    assert_eq!(reply.json()["code"], code);
}

#[tokio::test]
async fn the_token_is_returned_by_creation_only() {
    let api = api().await;
    let created = api
        .create(
            &api.a,
            json!({"role": "view", "password": "hunter2", "maxDownloads": 3}),
        )
        .await;
    let t = token(&created);
    assert_eq!(t.len(), 43);
    assert_eq!(created["url"], format!("/s/{t}"));
    assert_eq!(created["link"]["fileId"], api.a.id.to_string());
    assert_eq!(created["link"]["hasPassword"], true);
    assert_eq!(created["link"]["maxDownloads"], 3);
    assert!(!created.to_string().contains("hunter2"));

    let list_path = format!("/v1/files/{}/links", api.a.id);
    let list = api.call(Method::GET, &list_path, ALICE, None).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.json()["links"][0]["id"], created["link"]["id"]);
    let open = api
        .public(
            &format!("/v1/s/{t}"),
            "198.51.100.1",
            &[("rustdrive-link-password", "hunter2")],
        )
        .await;
    assert_eq!(open.status, StatusCode::OK);
    let file = format!("/v1/files/{}", api.a.id);
    let get = api.call(Method::GET, &file, ALICE, None).await;
    for reply in [list, open, get] {
        assert!(!reply.text().contains(&t), "{}", reply.text());
        assert!(!reply.text().contains("argon2"), "{}", reply.text());
    }
}

#[tokio::test]
async fn readers_cannot_manage_links() {
    let api = api().await;
    let created = api.create(&api.a, json!({"role": "view"})).await;
    let path = format!("/v1/files/{}/links", api.a.id);
    let reply = api
        .call(Method::POST, &path, VIC, Some(json!({"role": "view"})))
        .await;
    assert_problem(&reply, StatusCode::FORBIDDEN, "forbidden");
    let reply = api.call(Method::GET, &path, VIC, None).await;
    assert_problem(&reply, StatusCode::FORBIDDEN, "forbidden");
    let revoke = format!("/v1/links/{}", created["link"]["id"].as_str().unwrap());
    let reply = api.call(Method::DELETE, &revoke, VIC, None).await;
    assert_problem(&reply, StatusCode::FORBIDDEN, "forbidden");
}

#[tokio::test]
async fn invalid_links_are_refused() {
    let api = api().await;
    let path = format!("/v1/files/{}/links", api.a.id);
    for body in [
        json!({"role": "view", "maxDownloads": 0}),
        json!({"role": "view", "password": ""}),
        json!({"role": "view", "expiresAt": "2000-01-01T00:00:00Z"}),
    ] {
        let reply = api.call(Method::POST, &path, ALICE, Some(body)).await;
        assert_problem(&reply, StatusCode::BAD_REQUEST, "invalid_request");
    }
}

#[tokio::test]
async fn a_folder_link_browses_inside_and_pages_its_children() {
    let api = api().await;
    let t = token(&api.create(&api.a, json!({"role": "comment"})).await);

    let first = api.open(&t, "?pageSize=1").await;
    assert_eq!(first.status, StatusCode::OK, "{}", first.text());
    assert_eq!(first.headers["cache-control"], "no-store");
    let body = first.json();
    assert_eq!(body["role"], "comment");
    assert_eq!(body["rootId"], api.a.id.to_string());
    assert_eq!(body["node"]["name"], "A");
    assert_eq!(body["children"][0]["name"], "B");
    let next = body["nextPageToken"].as_str().unwrap();
    let second = api.open(&t, &format!("?pageSize=1&pageToken={next}")).await;
    assert_eq!(second.json()["children"][0]["name"], "report.txt");
    assert!(second.json().get("nextPageToken").is_none());

    let inner = api.open(&t, &format!("?nodeId={}", api.b.id)).await;
    assert_eq!(inner.status, StatusCode::OK);
    assert_eq!(inner.json()["node"]["id"], api.b.id.to_string());

    let escape = api.open(&t, &format!("?nodeId={}", api.sibling.id)).await;
    assert_problem(&escape, StatusCode::NOT_FOUND, "not_found");
}

#[tokio::test]
async fn a_page_token_continues_only_its_own_folder() {
    let api = api().await;
    let t = token(&api.create(&api.a, json!({"role": "view"})).await);
    let first = api.open(&t, "?pageSize=1").await.json();
    let next = first["nextPageToken"].as_str().unwrap();
    let elsewhere = api
        .open(&t, &format!("?nodeId={}&pageToken={next}", api.b.id))
        .await;
    assert_problem(&elsewhere, StatusCode::BAD_REQUEST, "invalid_request");
}

#[tokio::test]
async fn downloads_stream_the_file_until_the_cap() {
    let api = api().await;
    let t = token(
        &api.create(&api.a, json!({"role": "view", "maxDownloads": 1}))
            .await,
    );
    let path = format!("/v1/s/{t}/content?nodeId={}", api.report.id);
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // `#[tokio::test]` runs on one thread, so the body streams into this recorder.
    let guard = metrics::set_default_local_recorder(&recorder);

    let reply = api.public(&path, "198.51.100.1", &[]).await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.body, b"quarterly numbers");
    drop(guard);
    // Phase 7 (S12): link downloads count in the `share` series.
    let line = r#"rustdrive_download_bytes_total{interface="share"} 17"#;
    assert!(handle.render().lines().any(|l| l == line), "{line}");
    assert!(
        reply.headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    let again = api.public(&path, "198.51.100.1", &[]).await;
    assert_problem(&again, StatusCode::GONE, "link_gone");
    let audited = api
        .world
        .uow
        .events_of(rustdrive_domain::EventKind::LinkDownloaded)
        .await;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0].payload["client_ip"], "198.51.100.1");

    let open = api.open(&t, "").await;
    assert_problem(&open, StatusCode::GONE, "link_gone");
    assert!(!open.text().contains("report.txt"), "no node data");
}

#[tokio::test]
async fn a_folder_cannot_be_downloaded() {
    let api = api().await;
    let t = token(&api.create(&api.a, json!({"role": "view"})).await);
    let reply = api
        .public(&format!("/v1/s/{t}/content"), "198.51.100.1", &[])
        .await;
    assert_problem(&reply, StatusCode::BAD_REQUEST, "invalid_request");
}

#[tokio::test]
async fn revoked_and_expired_links_are_gone() {
    let api = api().await;
    let created = api.create(&api.a, json!({"role": "view"})).await;
    let revoke = format!("/v1/links/{}", created["link"]["id"].as_str().unwrap());
    let reply = api.call(Method::DELETE, &revoke, ALICE, None).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    assert_problem(
        &api.open(&token(&created), "").await,
        StatusCode::GONE,
        "link_gone",
    );

    let at = api.world.clock.now() + Duration::from_hours(1);
    let at = at.format(&Rfc3339).unwrap();
    let expiring = api
        .create(&api.a, json!({"role": "view", "expiresAt": at}))
        .await;
    assert_eq!(api.open(&token(&expiring), "").await.status, StatusCode::OK);
    api.world.clock.advance(Duration::from_hours(1));
    let gone = api.open(&token(&expiring), "").await;
    assert_problem(&gone, StatusCode::GONE, "link_gone");
    assert!(!gone.text().contains("\"A\""), "no node data");
}

#[tokio::test]
async fn unknown_tokens_are_not_found() {
    let api = api().await;
    let unknown = "A".repeat(43);
    assert_problem(
        &api.open(&unknown, "").await,
        StatusCode::NOT_FOUND,
        "not_found",
    );
}

#[tokio::test]
async fn passwords_are_required_and_limited_per_client() {
    let api = api().await;
    let t = token(
        &api.create(&api.a, json!({"role": "view", "password": "hunter2"}))
            .await,
    );
    let path = format!("/v1/s/{t}");
    let missing = api.public(&path, "198.51.100.1", &[]).await;
    assert_problem(&missing, StatusCode::UNAUTHORIZED, "password_required");
    assert!(!missing.headers.contains_key("www-authenticate"));
    assert!(!missing.text().contains("\"A\""), "no node data");

    let wrong = [("rustdrive-link-password", "guess")];
    for _ in 0..10 {
        let reply = api.public(&path, "198.51.100.1", &wrong).await;
        assert_problem(&reply, StatusCode::UNAUTHORIZED, "password_required");
    }
    let right = [("rustdrive-link-password", "hunter2")];
    let blocked = api.public(&path, "198.51.100.1", &right).await;
    assert_problem(&blocked, StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    let retry: u64 = blocked.headers["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&retry), "{retry}");

    // A forged left-most entry does not change the client; the proxy's entry does.
    let forged = api.public(&path, "203.0.113.9, 198.51.100.1", &right).await;
    assert_eq!(forged.status, StatusCode::TOO_MANY_REQUESTS);
    let other = api.public(&path, "198.51.100.2", &right).await;
    assert_eq!(other.status, StatusCode::OK, "{}", other.text());
}

#[tokio::test]
async fn passwords_the_header_cannot_carry_are_refused_at_creation() {
    let api = api().await;
    let path = format!("/v1/files/{}/links", api.a.id);
    for password in ["café", " pw", "pw "] {
        let body = json!({"role": "view", "password": password});
        let reply = api.call(Method::POST, &path, ALICE, Some(body)).await;
        assert_problem(&reply, StatusCode::BAD_REQUEST, "invalid_request");
    }
    let body = json!({"role": "view", "password": "open sesame"});
    let t = token(&api.create(&api.a, body).await);
    let header = [("rustdrive-link-password", "open sesame")];
    let reply = api
        .public(&format!("/v1/s/{t}"), "198.51.100.1", &header)
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
}

#[tokio::test]
async fn link_downloads_serve_no_ranges_and_are_not_cached() {
    let api = api().await;
    let t = token(&api.create(&api.a, json!({"role": "view"})).await);
    let path = format!("/v1/s/{t}/content?nodeId={}", api.report.id);
    let reply = api
        .public(&path, "198.51.100.1", &[("range", "bytes=0-3")])
        .await;
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.text());
    assert_eq!(reply.body, b"quarterly numbers", "the whole file");
    assert_eq!(reply.headers["accept-ranges"], "none");
    assert_eq!(reply.headers["cache-control"], "no-store");
}
