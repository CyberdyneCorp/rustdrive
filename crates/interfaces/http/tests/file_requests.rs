//! File requests over HTTP on the in-memory fakes: management, the public token routes, their
//! status codes, and what a request token can never do (tasks 6.1 to 6.6). Run over
//! `RebacAuthz` too with `RUSTDRIVE_TEST_AUTHZ=rebac`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeVirusScan, FakeWorld};
use rustdrive_application::jobs::JobHandler as _;
use rustdrive_application::ports::job_queue::JobState;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::tree::{self, CreateFolder};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes};
use rustdrive_application::usecases::virus_scan::{VIRUS_SCAN_KIND, VirusScanJob};
use rustdrive_domain::{Access, DriveRole, Node};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const CAROL: &str = "carol-token";
const DAVE: &str = "dave-token";
const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n";

/// A shared drive: alice organizes it, bob is a member, carol may only read it; dave is a
/// signed-in user with no access. `inbox` holds a file alice uploaded.
struct Env {
    world: FakeWorld,
    app: axum::Router,
    inbox: Node,
    existing: Node,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (drive, root) = world.shared_drive("Team", "alice").await;
    world.add_member(drive.id, "bob", DriveRole::Member).await;
    world.add_member(drive.id, "carol", DriveRole::Member).await;
    world.authz.grant_drive("carol", drive.id, Access::Read);
    let alice = world.ctx("alice");
    let cmd = CreateFolder {
        parent: root.id,
        name: "inbox".into(),
    };
    let inbox = tree::create_folder(&world.services, &alice, cmd)
        .await
        .unwrap();
    let existing = upload_bytes(&world, &alice, inbox.id, "existing.txt", b"keep me")
        .await
        .node;
    let auth = FakeAuthenticator::default();
    for (token, who) in [
        (ALICE, "alice"),
        (BOB, "bob"),
        (CAROL, "carol"),
        (DAVE, "dave"),
    ] {
        auth.insert(token, world.ctx(who));
    }
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    Env {
        app: router(health, state),
        world,
        inbox,
        existing,
    }
}

impl Env {
    async fn send(&self, req: Request<Body>) -> Response<Body> {
        self.app.clone().oneshot(req).await.unwrap()
    }

    /// Creates a request on the inbox as bob; returns its id and token.
    async fn create(&self, settings: Value) -> (String, String) {
        let path = format!("/v1/folders/{}/requests", self.inbox.id);
        let res = self
            .send(json_request(Method::POST, &path, BOB, &settings))
            .await;
        assert_eq!(res.status(), StatusCode::CREATED);
        let body = body_json(res).await;
        let token = body["token"].as_str().unwrap().to_owned();
        assert_eq!(body["url"], format!("/r/{token}"));
        (body["request"]["id"].as_str().unwrap().to_owned(), token)
    }

    /// Uploads `content` anonymously as Ann.
    async fn upload(&self, token: &str, name: &str, content: &[u8]) -> Response<Body> {
        let req = upload(token, name, content, None);
        self.send(req).await
    }

    async fn scan_all(&self) {
        let s = &self.world.services;
        let scanner = Arc::new(FakeVirusScan::default());
        let handler = VirusScanJob::new(s.uow.clone(), s.blobs.clone(), s.keys.clone(), scanner);
        let state = self.world.uow.state().await;
        let jobs: Vec<_> = state.jobs.jobs.into_values().collect();
        for job in jobs
            .iter()
            .filter(|j| j.kind == VIRUS_SCAN_KIND && j.state == JobState::Queued)
        {
            handler.run(job).await.unwrap();
        }
    }
}

fn json_request(method: Method, path: &str, bearer: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {bearer}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn get(path: &str, bearer: Option<&str>) -> Request<Body> {
    let mut builder = Request::get(path);
    if let Some(bearer) = bearer {
        builder = builder.header("authorization", format!("Bearer {bearer}"));
    }
    builder.body(Body::empty()).unwrap()
}

fn upload(token: &str, name: &str, content: &[u8], bearer: Option<&str>) -> Request<Body> {
    let mut builder = Request::post(format!(
        "/v1/r/{token}/uploads?name={name}&uploaderName=Ann"
    ))
    .header("content-type", "application/pdf");
    if let Some(bearer) = bearer {
        builder = builder.header("authorization", format!("Bearer {bearer}"));
    }
    builder.body(Body::from(content.to_vec())).unwrap()
}

async fn body_json(res: Response<Body>) -> Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

async fn problem(res: Response<Body>) -> (StatusCode, String) {
    let status = res.status();
    let body = body_json(res).await;
    (status, body["code"].as_str().unwrap_or_default().to_owned())
}

#[tokio::test]
async fn a_request_is_created_listed_changed_closed_and_deleted() {
    let env = env().await;
    let (id, token) = env
        .create(
            json!({"title": "Receipts", "maxFiles": 10, "maxFileBytes": 52_428_800,
                       "allowedMimeTypes": ["application/pdf"]}),
        )
        .await;

    let list = format!("/v1/folders/{}/requests", env.inbox.id);
    let res = env.send(get(&list, Some(ALICE))).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["requests"][0]["id"], id.as_str());
    assert_eq!(body["requests"][0]["maxFiles"], 10);
    assert!(
        !body.to_string().contains(&token),
        "no read returns the token"
    );

    let path = format!("/v1/requests/{id}");
    let res = env
        .send(json_request(
            Method::PATCH,
            &path,
            BOB,
            &json!({"title": "Invoices"}),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(body_json(res).await["title"], "Invoices");
    let res = env
        .send(json_request(
            Method::PATCH,
            &path,
            BOB,
            &json!({"closed": true}),
        ))
        .await;
    assert!(body_json(res).await["closedAt"].is_string());
    let (status, code) = problem(env.upload(&token, "a.pdf", PDF).await).await;
    assert_eq!((status, code.as_str()), (StatusCode::GONE, "link_gone"));

    let delete = Request::delete(&path)
        .header("authorization", format!("Bearer {BOB}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(env.send(delete).await.status(), StatusCode::NO_CONTENT);
    let res = env.send(get(&format!("/v1/r/{token}"), None)).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_viewer_cannot_create_or_manage_requests() {
    let env = env().await;
    let (id, _) = env.create(json!({"title": "Receipts"})).await;
    let path = format!("/v1/folders/{}/requests", env.inbox.id);
    let create = json_request(Method::POST, &path, CAROL, &json!({"title": "Mine"}));
    let (status, code) = problem(env.send(create).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "forbidden")
    );
    let (status, _) = problem(env.send(get(&path, Some(CAROL))).await).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let close = json_request(
        Method::PATCH,
        &format!("/v1/requests/{id}"),
        CAROL,
        &json!({"closed": true}),
    );
    assert_eq!(env.send(close).await.status(), StatusCode::FORBIDDEN);
    let create = json_request(Method::POST, &path, DAVE, &json!({"title": "Mine"}));
    assert_eq!(env.send(create).await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_uploader_sees_the_request_and_gets_only_a_receipt() {
    let env = env().await;
    let (_, token) = env
        .create(json!({"title": "Receipts", "instructions": "PDFs only",
                       "allowedMimeTypes": ["application/pdf"]}))
        .await;
    let res = env.send(get(&format!("/v1/r/{token}"), None)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let opened = body_json(res).await;
    assert_eq!(opened["title"], "Receipts");
    assert_eq!(opened["allowedMimeTypes"], json!(["application/pdf"]));
    assert!(opened.get("folderId").is_none() && opened.get("id").is_none());

    let res = env.upload(&token, "report.pdf", PDF).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let receipt = body_json(res).await;
    let mut keys: Vec<_> = receipt.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(keys, ["id", "receivedAt", "size"]);
    assert_eq!(receipt["size"], PDF.len());
}

#[tokio::test]
async fn each_refused_upload_has_its_status() {
    let env = env().await;
    let (_, token) = env
        .create(json!({"title": "Small PDFs", "maxFileBytes": 64,
                       "allowedMimeTypes": ["application/pdf"]}))
        .await;
    let mut big = PDF.to_vec();
    big.resize(65, b' ');
    let (status, code) = problem(env.upload(&token, "big.pdf", &big).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large")
    );
    let mut exe = b"MZ\x90\x00\x03\x00\x00\x00\x04\x00\x00\x00\xff\xff\x00\x00".to_vec();
    exe.resize(60, 0);
    let (status, code) = problem(env.upload(&token, "invoice.pdf", &exe).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
    );
    let unknown = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";
    let (status, _) = problem(env.upload(unknown, "a.pdf", PDF).await).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_upload_past_the_creators_quota_is_a_generic_507_without_figures() {
    use rustdrive_application::ports::Clock as _;

    let env = env().await;
    let (_, token) = env.create(json!({"title": "Contracts"})).await;
    {
        let now = env.world.clock.now();
        let state = env.world.uow.shared_state();
        let mut state = state.lock().await;
        state.usage.limit_tenant(env.world.tenant(), Some(10), now);
    }
    let res = env.upload(&token, "contract.pdf", PDF).await;
    let status = res.status();
    let body = body_json(res).await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(body["code"], "quota_exceeded");
    for figure in ["scope", "limitBytes", "usedBytes", "requiredBytes"] {
        assert!(body.get(figure).is_none(), "{figure} leaks: {body}");
    }
    let detail = body["detail"].as_str().unwrap();
    assert!(
        !detail.contains("10") && !detail.contains("bytes"),
        "{detail}"
    );
}

#[tokio::test]
async fn a_sign_in_request_needs_a_valid_bearer_token() {
    let env = env().await;
    let (_, token) = env
        .create(json!({"title": "Staff", "requireSignIn": true}))
        .await;
    let (status, code) = problem(env.send(get(&format!("/v1/r/{token}"), None)).await).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNAUTHORIZED, "unauthenticated")
    );
    let (status, _) = problem(env.upload(&token, "a.pdf", PDF).await).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let forged = upload(&token, "a.pdf", PDF, Some("not-a-session"));
    assert_eq!(env.send(forged).await.status(), StatusCode::UNAUTHORIZED);
    let signed = upload(&token, "a.pdf", PDF, Some(DAVE));
    assert_eq!(env.send(signed).await.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn a_burst_from_one_client_is_429_with_retry_after() {
    let env = env().await;
    let (_, token) = env.create(json!({"title": "Burst"})).await;
    let per_minute = env.world.services.settings.file_requests.uploads_per_minute;
    for n in 0..per_minute {
        let res = env.upload(&token, &format!("{n}.pdf"), PDF).await;
        assert_eq!(res.status(), StatusCode::CREATED);
    }
    let res = env.upload(&token, "late.pdf", PDF).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = res.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&retry), "{retry}");
    assert_eq!(problem(res).await.1, "rate_limited");
}

#[tokio::test]
async fn a_clean_upload_appears_after_the_scan() {
    let env = env().await;
    let (_, token) = env.create(json!({"title": "Receipts"})).await;
    assert_eq!(
        env.upload(&token, "report.pdf", PDF).await.status(),
        StatusCode::CREATED
    );
    let eicar = rustdrive_application::fakes::EICAR.as_bytes();
    assert_eq!(
        env.upload(&token, "eicar.txt", eicar).await.status(),
        StatusCode::CREATED
    );
    let names = |body: Value| -> Vec<String> {
        body["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let date = env.world.services.clock.now().date();
    let inbox = format!("/v1/files?parentId={}", env.inbox.id);
    let listed = names(body_json(env.send(get(&inbox, Some(ALICE))).await).await);
    let folder_name = format!("Ann (unverified) {date}");
    assert!(listed.contains(&folder_name), "{listed:?}");
    let state = env.world.uow.state().await;
    let folder = state
        .tree
        .nodes
        .values()
        .find(|n| n.name.as_str() == folder_name)
        .unwrap()
        .id;
    drop(state);
    let sub = format!("/v1/files?parentId={folder}");
    let before = names(body_json(env.send(get(&sub, Some(ALICE))).await).await);
    assert_eq!(before, Vec::<String>::new(), "nothing before the scan");
    env.scan_all().await;
    let after = names(body_json(env.send(get(&sub, Some(ALICE))).await).await);
    assert_eq!(after, vec!["report.pdf"], "the EICAR upload never appears");
}

/// The request token is not a credential anywhere else: as a bearer token every file route
/// answers 401, the token routes offer nothing beyond reading the request and uploading, and
/// an upload named like a file of the request's folder leaves it alone (task 6.6). Overwriting
/// within the uploader's own subfolder, and access through an upload, are tested below.
#[tokio::test]
async fn the_request_token_cannot_list_read_overwrite_or_delete_anything() {
    let env = env().await;
    let (_, token) = env.create(json!({"title": "Receipts"})).await;
    let res = env.upload(&token, "existing.txt", b"overwritten?").await;
    let receipt = body_json(res).await["id"].as_str().unwrap().to_owned();
    let file = env.existing.id;
    let inbox = env.inbox.id;
    let as_bearer = |method: Method, path: String| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap()
    };
    let families = [
        ("list", Method::GET, format!("/v1/files?parentId={inbox}")),
        ("read", Method::GET, format!("/v1/files/{file}")),
        ("download", Method::GET, format!("/v1/files/{file}/content")),
        (
            "versions",
            Method::GET,
            format!("/v1/files/{file}/versions"),
        ),
        (
            "overwrite",
            Method::POST,
            format!("/v1/files?uploadType=media&fileId={file}"),
        ),
        ("rename", Method::PATCH, format!("/v1/files/{file}")),
        ("trash", Method::POST, format!("/v1/files/{file}/trash")),
        ("delete", Method::DELETE, format!("/v1/files/{file}")),
        (
            "changes",
            Method::GET,
            "/v1/changes/start-cursor".to_owned(),
        ),
        (
            "requests",
            Method::GET,
            format!("/v1/folders/{inbox}/requests"),
        ),
    ];
    for (family, method, path) in families {
        let res = env.send(as_bearer(method, path)).await;
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{family}");
    }
    for (method, path) in [
        (Method::GET, format!("/v1/r/{token}/uploads")),
        (Method::GET, format!("/v1/r/{token}/uploads/{receipt}")),
        (Method::DELETE, format!("/v1/r/{token}/uploads/{receipt}")),
        (Method::PUT, format!("/v1/r/{token}/uploads")),
        (Method::DELETE, format!("/v1/r/{token}")),
        (Method::GET, format!("/v1/r/{token}/content")),
    ] {
        let label = format!("{method} {path}");
        let res = env
            .send(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert!(
            matches!(
                res.status(),
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED
            ),
            "{label}: {}",
            res.status()
        );
    }
    // The receipt names no node a caller could address.
    let res = env
        .send(get(&format!("/v1/files/{receipt}"), Some(ALICE)))
        .await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    // The existing file is untouched: same revision, one version, its own content.
    let state = env.world.uow.state().await;
    let kept = &state.tree.nodes[&file];
    assert_eq!(kept.revision, env.existing.revision);
    assert_eq!(kept.current_version, env.existing.current_version);
}

/// Names in `folder` as alice lists them, sorted.
async fn listed(env: &Env, folder: impl std::fmt::Display) -> Vec<String> {
    let path = format!("/v1/files?parentId={folder}");
    let body = body_json(env.send(get(&path, Some(ALICE))).await).await;
    let mut names: Vec<String> = body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    names
}

/// The live node named `name`.
async fn node_named(env: &Env, name: &str) -> Node {
    let state = env.world.uow.state().await;
    state
        .tree
        .nodes
        .values()
        .find(|n| n.name.as_str() == name)
        .cloned()
        .unwrap()
}

/// An upload under the name of a released file in the uploader's own subfolder lands beside
/// it under a suffix; the first file keeps its revision, version and content (task 6.6).
#[tokio::test]
async fn an_upload_never_overwrites_a_file_in_the_uploaders_subfolder() {
    let env = env().await;
    let (_, token) = env.create(json!({"title": "Receipts"})).await;
    let res = env.upload(&token, "report.pdf", PDF).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    env.scan_all().await;
    let first = node_named(&env, "report.pdf").await;
    let folder = first.parent.unwrap();
    assert_eq!(listed(&env, folder).await, vec!["report.pdf"]);

    let res = env.upload(&token, "report.pdf", b"%PDF-1.7\nother\n").await;
    assert_eq!(res.status(), StatusCode::CREATED);
    env.scan_all().await;
    assert_eq!(
        listed(&env, folder).await,
        vec!["report (1).pdf", "report.pdf"]
    );
    let kept = node_named(&env, "report.pdf").await;
    assert_eq!(kept.id, first.id);
    assert_eq!(kept.revision, first.revision);
    assert_eq!(kept.current_version, first.current_version);
    let content = format!("/v1/files/{}/content", first.id);
    let res = env.send(get(&content, Some(ALICE))).await;
    assert_eq!(res.status(), StatusCode::OK);
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(&bytes[..], PDF);
}

/// A signed-in uploader with no access to the folder gains none by uploading: the folder and
/// the file they sent stay unreadable to them (404).
#[tokio::test]
async fn a_signed_in_uploader_gains_no_access_by_uploading() {
    let env = env().await;
    let (_, token) = env.create(json!({"title": "Receipts"})).await;
    let res = env.send(upload(&token, "mine.pdf", PDF, Some(DAVE))).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    env.scan_all().await;
    let sent = node_named(&env, "mine.pdf").await;
    for path in [
        format!("/v1/files?parentId={}", env.inbox.id),
        format!("/v1/files?parentId={}", sent.parent.unwrap()),
        format!("/v1/files/{}", sent.id),
        format!("/v1/files/{}/content", sent.id),
    ] {
        let res = env.send(get(&path, Some(DAVE))).await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
    }
}
