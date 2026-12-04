//! The `/v1` contract: authentication, scopes, the `POST /v1/files` dispatcher and the 501
//! stubs, all answering problem+json with a stable code.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_domain::Scope;
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const MEMBER: &str = "member-token";
const READER: &str = "read-only-token";
const ADMIN: &str = "admin-token";
const FILE: &str = "/v1/files/0190a5e0-0000-7000-8000-000000000001";

fn app() -> axum::Router {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(MEMBER, world.ctx("alice"));
    let mut reader = world.ctx("bob");
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    auth.insert(ADMIN, world.admin_ctx("root"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        services: Arc::new(world.services),
    };
    router(health, state)
}

fn request(method: Method, path: &str, token: Option<&str>) -> axum::http::request::Builder {
    let builder = Request::builder().method(method).uri(path);
    match token {
        Some(t) => builder.header("authorization", format!("Bearer {t}")),
        None => builder,
    }
}

/// Sends the request and returns status, content type and the JSON body.
async fn send(req: Request<Body>) -> (StatusCode, String, Value) {
    let res = app().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, content_type, body)
}

async fn problem(req: Request<Body>) -> (StatusCode, String) {
    let (status, content_type, body) = send(req).await;
    assert_eq!(content_type, "application/problem+json", "{body}");
    assert_eq!(body["status"], status.as_u16(), "{body}");
    (status, body["code"].as_str().unwrap().to_owned())
}

fn json(method: Method, path: &str, token: &str, body: &str) -> Request<Body> {
    request(method, path, Some(token))
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

fn empty(method: Method, path: &str, token: Option<&str>) -> Request<Body> {
    request(method, path, token).body(Body::empty()).unwrap()
}

/// One valid request per phase-1 operation (POST /v1/files in both forms).
#[allow(clippy::too_many_lines, reason = "a flat table of requests")]
fn stub_requests() -> Vec<Request<Body>> {
    let file = FILE;
    let version = format!("{FILE}/versions/0190a5e0-0000-7000-8000-000000000002");
    let upload = "/v1/uploads/0190a5e0-0000-7000-8000-000000000003";
    let drive = "/v1/drives/0190a5e0-0000-7000-8000-000000000004";
    vec![
        json(
            Method::POST,
            "/v1/files",
            MEMBER,
            r#"{"kind":"folder","parentId":"0190a5e0-0000-7000-8000-000000000009","name":"Reports"}"#,
        ),
        request(
            Method::POST,
            "/v1/files?uploadType=media&name=a.txt&parentId=0190a5e0-0000-7000-8000-000000000009",
            Some(MEMBER),
        )
        .header("content-type", "text/plain")
        .body(Body::from("hello"))
        .unwrap(),
        empty(
            Method::GET,
            "/v1/files?parentId=0190a5e0-0000-7000-8000-000000000009",
            Some(MEMBER),
        ),
        empty(Method::GET, file, Some(MEMBER)),
        json(Method::PATCH, file, MEMBER, r#"{"name":"b"}"#),
        empty(Method::DELETE, file, Some(MEMBER)),
        json(
            Method::POST,
            &format!("{file}/copy"),
            MEMBER,
            r#"{"parentId":"0190a5e0-0000-7000-8000-000000000009"}"#,
        ),
        empty(Method::GET, &format!("{file}/content"), Some(MEMBER)),
        empty(Method::POST, &format!("{file}/trash"), Some(MEMBER)),
        empty(Method::POST, &format!("{file}/restore"), Some(MEMBER)),
        empty(
            Method::GET,
            "/v1/trash?driveId=0190a5e0-0000-7000-8000-000000000004",
            Some(MEMBER),
        ),
        empty(
            Method::DELETE,
            "/v1/trash?driveId=0190a5e0-0000-7000-8000-000000000004",
            Some(MEMBER),
        ),
        empty(Method::OPTIONS, "/v1/uploads", None),
        empty(Method::POST, "/v1/uploads", Some(MEMBER)),
        empty(Method::HEAD, upload, Some(MEMBER)),
        empty(Method::PATCH, upload, Some(MEMBER)),
        empty(Method::DELETE, upload, Some(MEMBER)),
        empty(Method::GET, &format!("{file}/versions"), Some(MEMBER)),
        empty(Method::GET, &version, Some(MEMBER)),
        json(Method::PATCH, &version, MEMBER, r#"{"label":"final"}"#),
        empty(Method::DELETE, &version, Some(MEMBER)),
        empty(Method::POST, &format!("{version}/restore"), Some(MEMBER)),
        empty(Method::GET, "/v1/drives", Some(MEMBER)),
        json(Method::POST, "/v1/drives", MEMBER, r#"{"name":"Team"}"#),
        empty(Method::GET, drive, Some(MEMBER)),
        json(Method::PATCH, drive, MEMBER, r#"{"name":"Team 2"}"#),
        empty(Method::GET, &format!("{drive}/members"), Some(MEMBER)),
        json(
            Method::PUT,
            &format!("{drive}/members/carol"),
            MEMBER,
            r#"{"role":"member"}"#,
        ),
        empty(
            Method::DELETE,
            &format!("{drive}/members/carol"),
            Some(MEMBER),
        ),
        empty(Method::GET, "/v1/changes/start-cursor", Some(MEMBER)),
        empty(Method::GET, "/v1/changes?cursor=abc", Some(MEMBER)),
        empty(Method::GET, "/v1/admin/audit", Some(ADMIN)),
        empty(Method::GET, "/v1/admin/audit/export", Some(ADMIN)),
        json(Method::POST, "/v1/admin/audit/verify", ADMIN, "{}"),
        empty(Method::GET, "/v1/admin/keys", Some(ADMIN)),
        empty(Method::POST, "/v1/admin/keys/rotate", Some(ADMIN)),
        json(
            Method::POST,
            "/v1/admin/keys/shred",
            ADMIN,
            r#"{"target":"blob","versionId":"0190a5e0-0000-7000-8000-000000000002"}"#,
        ),
        empty(Method::GET, "/v1/admin/jobs?state=dead", Some(ADMIN)),
        empty(
            Method::POST,
            "/v1/admin/jobs/0190a5e0-0000-7000-8000-000000000005/requeue",
            Some(ADMIN),
        ),
    ]
}

#[tokio::test]
async fn every_stub_answers_501_with_a_code() {
    let cases = stub_requests();
    assert_eq!(cases.len(), 39);
    for req in cases {
        let label = format!("{} {}", req.method(), req.uri());
        let res = app().oneshot(req).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_IMPLEMENTED, "{label}");
        assert_eq!(
            res.headers()["content-type"],
            "application/problem+json",
            "{label}"
        );
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        if !bytes.is_empty() {
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["code"], "not_implemented", "{label}");
        }
    }
}

#[tokio::test]
async fn missing_or_unknown_token_is_401_with_a_challenge() {
    let res = app().oneshot(empty(Method::GET, FILE, None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(res.headers().contains_key("www-authenticate"));
    let (status, code) = problem(empty(Method::GET, FILE, Some("forged"))).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNAUTHORIZED, "unauthenticated")
    );
}

#[tokio::test]
async fn routes_require_their_scope() {
    let (status, code) = problem(json(Method::PATCH, FILE, READER, "{}")).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "insufficient_scope")
    );
    let (status, code) = problem(empty(Method::GET, "/v1/admin/keys", Some(MEMBER))).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "insufficient_scope")
    );
    let (status, _) = problem(empty(Method::GET, FILE, Some(READER))).await;
    assert_eq!(
        status,
        StatusCode::NOT_IMPLEMENTED,
        "read scope suffices for GET"
    );
}

#[tokio::test]
async fn post_files_dispatches_on_upload_type_and_content_type() {
    let req = request(Method::POST, "/v1/files", Some(MEMBER))
        .header("content-type", "text/plain")
        .body(Body::from("hello"))
        .unwrap();
    let (status, code) = problem(req).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
    );

    let req = empty(Method::POST, "/v1/files?uploadType=multipart", Some(MEMBER));
    let (status, code) = problem(req).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
}

#[tokio::test]
async fn post_files_authenticates_before_rejecting_the_body() {
    let req = request(Method::POST, "/v1/files", None)
        .header("content-type", "text/plain")
        .body(Body::from("hello"))
        .unwrap();
    let (status, code) = problem(req).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::UNAUTHORIZED, "unauthenticated")
    );

    let req = empty(Method::POST, "/v1/files?uploadType=multipart", None);
    let (status, _) = problem(req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let req = empty(Method::POST, "/v1/files?uploadType=multipart", Some(READER));
    let (status, code) = problem(req).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::FORBIDDEN, "insufficient_scope")
    );
}

#[tokio::test]
async fn malformed_input_is_a_400_problem() {
    let (status, code) = problem(empty(Method::GET, "/v1/files/not-a-uuid", Some(MEMBER))).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
    let (status, code) = problem(json(Method::POST, "/v1/files", MEMBER, "{not json")).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::BAD_REQUEST, "invalid_request")
    );
}

#[tokio::test]
async fn unknown_paths_and_methods_are_problems() {
    let (status, code) = problem(empty(Method::GET, "/v1/nope", Some(MEMBER))).await;
    assert_eq!(
        (status, code.as_str()),
        (StatusCode::NOT_FOUND, "not_found")
    );
    let (status, _) = problem(empty(Method::PUT, "/v1/trash", Some(MEMBER))).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn the_openapi_document_is_served() {
    let (status, content_type, body) = send(empty(Method::GET, "/openapi.json", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/json");
    assert_eq!(body["openapi"], "3.1.0");
    assert!(body["paths"]["/v1/files"]["post"].is_object());
}
