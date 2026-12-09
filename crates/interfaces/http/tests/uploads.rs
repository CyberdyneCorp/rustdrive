//! Simple and tus uploads over HTTP, on in-memory fakes. Two routers sharing one fake database
//! and blob store stand for two API nodes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_application::{Services, UnitOfWork as _};
use rustdrive_domain::{Node, NodeId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const CHUNK: usize = 5 * 1024 * 1024;

struct Env {
    world: FakeWorld,
    root: Node,
}

async fn env() -> Env {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    Env { world, root }
}

/// An API node over `services`; every node shares the world's database and blob store.
fn node(env: &Env, services: Services) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, env.world.ctx("alice"));
    auth.insert(BOB, env.world.ctx("bob"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(services)),
    };
    router(health, state)
}

/// A second node: same database and blob store, its own (cold) key cache.
fn other_node(env: &Env) -> axum::Router {
    let mut services = env.world.services.clone();
    services.keys = ContentKeys::new(env.world.kms.clone());
    node(env, services)
}

fn request(method: Method, path: &str, token: &str) -> axum::http::request::Builder {
    Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
}

fn header(res: &Response<Body>, name: &str) -> Option<String> {
    res.headers()
        .get(name)
        .map(|v| v.to_str().unwrap().to_owned())
}

async fn json(res: Response<Body>) -> Value {
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

fn metadata(parent: NodeId, name: &str) -> String {
    format!(
        "parentId {},name {},mimeType {}",
        STANDARD.encode(parent.as_uuid().to_string()),
        STANDARD.encode(name),
        STANDARD.encode("application/x-iso9660-image"),
    )
}

fn create(parent: NodeId, name: &str, length: usize, token: &str) -> Request<Body> {
    request(Method::POST, "/v1/uploads", token)
        .header("tus-resumable", "1.0.0")
        .header("upload-length", length)
        .header("upload-metadata", metadata(parent, name))
        .body(Body::empty())
        .unwrap()
}

fn patch(location: &str, offset: usize, data: &[u8], token: &str) -> Request<Body> {
    request(Method::PATCH, location, token)
        .header("tus-resumable", "1.0.0")
        .header("content-type", "application/offset+octet-stream")
        .header("upload-offset", offset)
        .header("content-length", data.len())
        .body(Body::from(data.to_vec()))
        .unwrap()
}

fn head(location: &str, token: &str) -> Request<Body> {
    request(Method::HEAD, location, token)
        .header("tus-resumable", "1.0.0")
        .body(Body::empty())
        .unwrap()
}

async fn send(app: &axum::Router, req: Request<Body>) -> Response<Body> {
    app.clone().oneshot(req).await.unwrap()
}

/// Starts an upload on `app` and returns its `Location`.
async fn start(app: &axum::Router, env: &Env, name: &str, length: usize) -> String {
    let res = send(app, create(env.root.id, name, length, ALICE)).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert_eq!(header(&res, "upload-offset").as_deref(), Some("0"));
    header(&res, "location").unwrap()
}

fn pattern(len: usize) -> Vec<u8> {
    (0..len).map(|i| u8::try_from(i % 253).unwrap()).collect()
}

#[tokio::test]
async fn options_advertises_tus_and_the_chunk_multiple() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let res = send(
        &app,
        Request::options("/v1/uploads").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(header(&res, "tus-version").as_deref(), Some("1.0.0"));
    assert_eq!(header(&res, "tus-resumable").as_deref(), Some("1.0.0"));
    assert_eq!(
        header(&res, "tus-extension").as_deref(),
        Some("creation,termination")
    );
    let max = env.world.services.settings.upload_max_bytes.to_string();
    assert_eq!(header(&res, "tus-max-size"), Some(max));
    assert_eq!(
        header(&res, "rustdrive-chunk-multiple").as_deref(),
        Some("5242880")
    );
}

#[tokio::test]
async fn a_tus_upload_resumes_on_another_node_and_names_the_file() {
    let env = env().await;
    let (a, b) = (node(&env, env.world.services.clone()), other_node(&env));
    let data = pattern(CHUNK + 4321);
    let location = start(&a, &env, "disk.iso", data.len()).await;

    let res = send(&a, patch(&location, 0, &data[..CHUNK], ALICE)).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(header(&res, "upload-offset"), Some(CHUNK.to_string()));
    assert_eq!(header(&res, "rustdrive-file-id"), None);

    // The client lost its connection; it asks the other node where to continue.
    let res = send(&b, head(&location, ALICE)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(header(&res, "upload-offset"), Some(CHUNK.to_string()));
    assert_eq!(header(&res, "upload-length"), Some(data.len().to_string()));
    assert_eq!(header(&res, "cache-control").as_deref(), Some("no-store"));

    let res = send(&b, patch(&location, CHUNK, &data[CHUNK..], ALICE)).await;
    assert_eq!(res.status(), StatusCode::NO_CONTENT);
    assert_eq!(header(&res, "upload-offset"), Some(data.len().to_string()));
    let file: Uuid = header(&res, "rustdrive-file-id").unwrap().parse().unwrap();

    let state = env.world.uow.state().await;
    let node = &state.tree.nodes[&NodeId::from_uuid(file)];
    assert_eq!(node.name.as_str(), "disk.iso");
    assert_eq!(node.size, data.len() as u64);
    assert_eq!(
        node.mime_type.as_deref(),
        Some("application/x-iso9660-image")
    );
    drop(state);

    let res = send(&a, head(&location, ALICE)).await;
    assert_eq!(header(&res, "rustdrive-file-id"), Some(file.to_string()));
}

#[tokio::test]
async fn refused_chunks_answer_tus_problems_and_keep_the_offset() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let data = pattern(CHUNK + 10);
    let location = start(&app, &env, "a.bin", data.len()).await;

    let cases = [
        (
            patch(&location, 7, &data[..CHUNK], ALICE),
            StatusCode::CONFLICT,
            "offset_mismatch",
        ),
        (
            patch(&location, 0, &data[..1000], ALICE),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
        (
            patch(&location, 0, &data[..CHUNK], BOB),
            StatusCode::NOT_FOUND,
            "not_found",
        ),
        (
            request(Method::PATCH, &location, ALICE)
                .header("content-type", "application/octet-stream")
                .header("upload-offset", 0)
                .body(Body::from(vec![0; 10]))
                .unwrap(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
        ),
        (
            request(Method::PATCH, &location, ALICE)
                .header("content-type", "application/offset+octet-stream")
                .body(Body::from(vec![0; 10]))
                .unwrap(),
            StatusCode::BAD_REQUEST,
            "invalid_request",
        ),
    ];
    for (req, status, code) in cases {
        let res = send(&app, req).await;
        assert_eq!(res.status(), status);
        assert_eq!(header(&res, "tus-resumable").as_deref(), Some("1.0.0"));
        assert_eq!(json(res).await["code"], code);
    }
    let res = send(&app, head(&location, BOB)).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "another user's upload");
    let res = send(&app, head(&location, ALICE)).await;
    assert_eq!(header(&res, "upload-offset").as_deref(), Some("0"));
}

#[tokio::test]
async fn creating_an_upload_checks_its_headers() {
    let env = env().await;
    let mut services = env.world.services.clone();
    services.settings.upload_max_bytes = 1000;
    let app = node(&env, services);

    let res = send(&app, create(env.root.id, "big", 1001, ALICE)).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);

    let no_length = request(Method::POST, "/v1/uploads", ALICE)
        .header("upload-metadata", metadata(env.root.id, "x"))
        .body(Body::empty())
        .unwrap();
    let bad_metadata = request(Method::POST, "/v1/uploads", ALICE)
        .header("upload-length", 3)
        .header("upload-metadata", "parentId !!!")
        .body(Body::empty())
        .unwrap();
    let no_target = request(Method::POST, "/v1/uploads", ALICE)
        .header("upload-length", 3)
        .body(Body::empty())
        .unwrap();
    for req in [no_length, bad_metadata, no_target] {
        let res = send(&app, req).await;
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    }

    let old_tus = request(Method::POST, "/v1/uploads", ALICE)
        .header("tus-resumable", "0.2.2")
        .header("upload-length", 3)
        .header("upload-metadata", metadata(env.root.id, "x"))
        .body(Body::empty())
        .unwrap();
    let res = send(&app, old_tus).await;
    assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED);
}

/// tus 1.0: every request but `OPTIONS` that names another protocol version is refused.
#[tokio::test]
async fn every_tus_method_refuses_a_foreign_protocol_version() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let data = pattern(10);
    let location = start(&app, &env, "a.bin", data.len()).await;
    let old = |method: Method, body: Body| {
        request(method, &location, ALICE)
            .header("tus-resumable", "0.2.2")
            .header("content-type", "application/offset+octet-stream")
            .header("upload-offset", 0)
            .header("content-length", 10)
            .body(body)
            .unwrap()
    };

    for (method, body) in [
        (Method::HEAD, Body::empty()),
        (Method::PATCH, Body::from(data.clone())),
        (Method::DELETE, Body::empty()),
    ] {
        let res = send(&app, old(method.clone(), body)).await;
        assert_eq!(res.status(), StatusCode::PRECONDITION_FAILED, "{method}");
        assert_eq!(header(&res, "tus-resumable").as_deref(), Some("1.0.0"));
    }
    let res = send(&app, head(&location, ALICE)).await;
    assert_eq!(res.status(), StatusCode::OK, "the upload is untouched");
    assert_eq!(header(&res, "upload-offset").as_deref(), Some("0"));
}

#[tokio::test]
async fn an_empty_upload_is_committed_on_creation() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let res = send(&app, create(env.root.id, "empty.txt", 0, ALICE)).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    assert!(header(&res, "rustdrive-file-id").is_some());
}

#[tokio::test]
async fn terminating_an_upload_discards_it() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let data = pattern(CHUNK + 1);
    let location = start(&app, &env, "a.bin", data.len()).await;
    send(&app, patch(&location, 0, &data[..CHUNK], ALICE)).await;

    let delete = |token| {
        request(Method::DELETE, &location, token)
            .header("tus-resumable", "1.0.0")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        send(&app, delete(BOB)).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        send(&app, delete(ALICE)).await.status(),
        StatusCode::NO_CONTENT
    );
    let res = send(&app, head(&location, ALICE)).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    let mut tx = env.world.uow.begin().await.unwrap();
    let id = location.rsplit('/').next().unwrap().parse().unwrap();
    let gone = tx
        .uploads()
        .get(
            env.world.tenant(),
            rustdrive_domain::UploadId::from_uuid(id),
        )
        .await
        .unwrap();
    assert_eq!(gone, None);
    let staged = env.world.blobs.keys();
    assert!(
        staged.iter().all(|k| !k.starts_with("staging/")),
        "{staged:?}"
    );
}

fn simple(parent: NodeId, name: &str, data: &[u8]) -> Request<Body> {
    let path = format!(
        "/v1/files?uploadType=media&parentId={}&name={name}",
        parent.as_uuid()
    );
    request(Method::POST, &path, ALICE)
        .header("content-type", "text/plain")
        .body(Body::from(data.to_vec()))
        .unwrap()
}

#[tokio::test]
async fn a_simple_upload_answers_201_with_the_file() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let res = send(&app, simple(env.root.id, "notes.txt", b"hello")).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let etag = header(&res, "etag").unwrap();
    let file = json(res).await;
    assert_eq!(file["name"], "notes.txt");
    assert_eq!(file["kind"], "file");
    assert_eq!(file["size"], 5);
    assert_eq!(file["mimeType"], "text/plain");
    assert_eq!(file["parentId"], env.root.id.as_uuid().to_string());
    assert_eq!(file["etag"], etag);
    assert!(file["currentVersionId"].is_string());

    // A new version of it, by fileId.
    let path = format!(
        "/v1/files?uploadType=media&fileId={}",
        file["id"].as_str().unwrap()
    );
    let req = request(Method::POST, &path, ALICE)
        .body(Body::from("hello, again"))
        .unwrap();
    let res = send(&app, req).await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let again = json(res).await;
    assert_eq!(again["id"], file["id"]);
    assert_eq!(again["size"], 12);
    assert_eq!(again["mimeType"], "application/octet-stream");
    assert_ne!(again["currentVersionId"], file["currentVersionId"]);
}

#[tokio::test]
async fn a_simple_upload_over_the_limit_is_413() {
    let env = env().await;
    let mut services = env.world.services.clone();
    services.settings.simple_upload_max_bytes = 10;
    let app = node(&env, services);
    let res = send(&app, simple(env.root.id, "big.txt", &[b'x'; 11])).await;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json(res).await["code"], "payload_too_large");
    let res = send(&app, simple(env.root.id, "ok.txt", &[b'x'; 10])).await;
    assert_eq!(res.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn uploaded_bytes_are_counted() {
    let env = env().await;
    let app = node(&env, env.world.services.clone());
    let recorder = metrics_exporter_prometheus::PrometheusBuilder::new().build_recorder();
    let handle = recorder.handle();
    // `#[tokio::test]` runs on one thread, so the handlers record into this recorder.
    let _guard = metrics::set_default_local_recorder(&recorder);

    send(&app, simple(env.root.id, "a.txt", &[1; 1000])).await;
    let data = pattern(CHUNK + 24);
    let location = start(&app, &env, "b.bin", data.len()).await;
    send(&app, patch(&location, 0, &data[..CHUNK], ALICE)).await;
    send(&app, patch(&location, CHUNK, &data[CHUNK..], ALICE)).await;

    let expected = 1000 + data.len();
    let text = handle.render();
    assert!(
        text.contains(&format!(
            r#"rustdrive_upload_bytes_total{{interface="api"}} {expected}"#
        )),
        "{text}"
    );
}
