//! `GET /v1/admin/jobs` and `POST /v1/admin/jobs/{jobId}/requeue` against the fakes.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::jobs::testing::{dead_job, enqueue};
use rustdrive_domain::{EventKind, Scope};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::Value;
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
/// Admin scope, but not the `drive.admin.jobs` permission.
const SCOPED_MEMBER: &str = "scoped-member-token";
const MEMBER: &str = "member-token";

fn app(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut scoped = world.ctx("alice");
    scoped.scopes = BTreeSet::from([Scope::Read, Scope::Admin]);
    auth.insert(SCOPED_MEMBER, scoped);
    auth.insert(MEMBER, world.ctx("bob"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    // A fresh router per request: page tokens must verify across them, as across api nodes.
    router_with_page_tokens(health, state, PageTokens::new(b"admin-jobs-test-key"))
}

async fn send(world: &FakeWorld, method: Method, path: &str, token: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let res = app(world).oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn admins_list_dead_jobs_by_default_and_page_through_them() {
    let world = FakeWorld::new();
    let mut dead = Vec::new();
    for _ in 0..3 {
        dead.push(dead_job(&world, "trash.purge").await.to_string());
    }
    enqueue(&world, "trash.purge", 3).await;

    let (status, body) = send(&world, Method::GET, "/v1/admin/jobs?pageSize=2", ADMIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["jobs"].as_array().unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(first[0]["state"], "dead");
    assert_eq!(first[0]["lastError"], "boom");
    assert_eq!(first[0]["kind"], "trash.purge");
    let token = body["nextPageToken"].as_str().unwrap();

    let path = format!("/v1/admin/jobs?pageSize=2&pageToken={token}");
    let (status, body) = send(&world, Method::GET, &path, ADMIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut ids: Vec<String> = first
        .iter()
        .chain(body["jobs"].as_array().unwrap())
        .map(|j| j["id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    dead.sort();
    assert_eq!(ids, dead);
    assert!(body.get("nextPageToken").is_none(), "{body}");

    let (_, queued) = send(
        &world,
        Method::GET,
        "/v1/admin/jobs?state=queued&kind=trash.purge",
        ADMIN,
    )
    .await;
    assert_eq!(queued["jobs"].as_array().unwrap().len(), 1, "{queued}");
}

#[tokio::test]
async fn requeue_moves_a_dead_job_back_to_the_queue() {
    let world = FakeWorld::new();
    let id = dead_job(&world, "trash.purge").await;
    let path = format!("/v1/admin/jobs/{id}/requeue");

    let (status, body) = send(&world, Method::POST, &path, ADMIN).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], id.to_string());
    assert_eq!(body["state"], "queued");
    assert_eq!(body["attempts"], 0);
    assert_eq!(world.uow.events_of(EventKind::JobRequeued).await.len(), 1);

    let (status, body) = send(&world, Method::POST, &path, ADMIN).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no longer dead: {body}");
    assert_eq!(body["code"], "not_found");
}

#[tokio::test]
async fn callers_need_the_admin_scope_and_the_jobs_permission() {
    let world = FakeWorld::new();
    let id = dead_job(&world, "trash.purge").await;
    let requeue = format!("/v1/admin/jobs/{id}/requeue");

    let (status, body) = send(&world, Method::GET, "/v1/admin/jobs", MEMBER).await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::FORBIDDEN, Some("insufficient_scope"))
    );
    for (method, path) in [(Method::GET, "/v1/admin/jobs"), (Method::POST, &*requeue)] {
        let (status, body) = send(&world, method, path, SCOPED_MEMBER).await;
        assert_eq!(
            (status, body["code"].as_str()),
            (StatusCode::FORBIDDEN, Some("forbidden")),
            "{path}"
        );
    }
    assert_eq!(world.uow.events_of(EventKind::AuthzDenied).await.len(), 2);
    assert_eq!(world.uow.events_of(EventKind::JobRequeued).await.len(), 0);
}

#[tokio::test]
async fn malformed_job_ids_are_400() {
    let world = FakeWorld::new();
    let (status, body) = send(
        &world,
        Method::POST,
        "/v1/admin/jobs/not-a-uuid/requeue",
        ADMIN,
    )
    .await;
    assert_eq!(
        (status, body["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_request"))
    );
}

#[tokio::test]
async fn a_page_token_only_continues_the_listing_it_came_from() {
    let world = FakeWorld::new();
    for _ in 0..3 {
        dead_job(&world, "trash.purge").await;
    }
    let (_, body) = send(&world, Method::GET, "/v1/admin/jobs?pageSize=1", ADMIN).await;
    let token = body["nextPageToken"].as_str().unwrap().to_owned();

    let other_query = format!("/v1/admin/jobs?pageSize=1&state=queued&pageToken={token}");
    let (status, body) = send(&world, Method::GET, &other_query, ADMIN).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "invalid_request");

    let raw_cursor = body_job_id(&world).await;
    let forged = format!("/v1/admin/jobs?pageSize=1&pageToken={raw_cursor}");
    let (status, _) = send(&world, Method::GET, &forged, ADMIN).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a bare repository cursor is refused"
    );
}

/// The ID of the first dead job, i.e. what an unsigned repository cursor would look like.
async fn body_job_id(world: &FakeWorld) -> String {
    let (_, body) = send(world, Method::GET, "/v1/admin/jobs?pageSize=1", ADMIN).await;
    body["jobs"][0]["id"].as_str().unwrap().to_owned()
}
