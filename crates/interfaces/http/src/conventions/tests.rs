//! The conventions' middleware and extractors on a dummy router, with fake ports.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::Query;
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use http_body_util::BodyExt;
use rustdrive_api_types::headers::IDEMPOTENCY_KEY;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld};
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::Scope;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tower::ServiceExt;
use uuid::Uuid;

use super::*;
use crate::auth::Authenticated;
use rustdrive_application::ErrorCode;

use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const STRANGER: &str = "other-tenant-token";
const READER: &str = "read-only-token";

struct Harness {
    world: FakeWorld,
    router: Router,
    creates: Arc<AtomicUsize>,
    /// Holds `/v1/slow` until notified.
    gate: Arc<Notify>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    page_token: Option<String>,
    fields: Option<String>,
}

fn current_tag() -> EntityTag {
    EntityTag::for_revision(Uuid::from_u128(1), 2)
}

fn routes(creates: Arc<AtomicUsize>, gate: Arc<Notify>) -> Router<AppState> {
    let counter = creates.clone();
    let create = move |Json(body): Json<Value>| {
        let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
        async move { created(n, &body) }
    };
    let slow = move |Json(body): Json<Value>| {
        let n = creates.fetch_add(1, Ordering::SeqCst) + 1;
        let gate = gate.clone();
        async move {
            gate.notified().await;
            created(n, &body)
        }
    };
    Router::new()
        .route("/v1/things", post(create.clone()).patch(update_thing))
        .route("/v1/files", post(create))
        .route("/v1/slow", post(slow))
        .route("/v1/fail", post(fail))
        .route("/v1/big", post(big))
        .route("/v1/things/one", get(get_thing))
        .route("/v1/list", get(list))
}

fn created(n: usize, body: &Value) -> Response {
    let headers = [
        (header::ETAG, format!("\"v{n}\"")),
        (header::LOCATION, format!("/v1/things/{n}")),
        (
            header::HeaderName::from_static("x-unlisted"),
            "1".to_owned(),
        ),
    ];
    let body = Json(json!({"n": n, "echo": body}));
    (StatusCode::CREATED, headers, body).into_response()
}

async fn fail() -> ApiError {
    ApiError::new(ErrorCode::NameConflict, "taken")
}

async fn big(Json(_): Json<Value>) -> Json<Value> {
    Json(json!({"blob": "x".repeat(70 * 1024)}))
}

async fn get_thing(Query(q): Query<ListQuery>) -> ApiResult<Tagged<Json<Value>>> {
    let fields = Fields::parse(q.fields.as_deref())?;
    let thing = json!({"id": "one", "name": "Thing", "size": 3});
    Ok(Tagged(current_tag(), fields.respond(&thing)?))
}

async fn update_thing(if_match: IfMatch) -> ApiResult<StatusCode> {
    if_match.check(&current_tag())?;
    Ok(StatusCode::NO_CONTENT)
}

/// Three items; each page holds one. The cursor is the next index.
async fn list(
    Authenticated(ctx): Authenticated,
    tokens: PageTokens,
    Query(q): Query<ListQuery>,
    axum::extract::State(state): axum::extract::State<AppState>,
) -> ApiResult<Json<Value>> {
    let now = state.services_for(&ctx).await?.clock.now();
    let binding = QueryBinding::new("test.list");
    let cursor = tokens.verify_opt(ctx.tenant, &binding, q.page_token.as_deref(), now)?;
    let index: u32 = cursor.map_or(0, |c| c.0.parse().unwrap());
    let next = (index < 2).then(|| {
        tokens.sign(
            ctx.tenant,
            &binding,
            &PageCursor((index + 1).to_string()),
            now,
        )
    });
    let next = next.transpose()?;
    Ok(Json(json!({"items": [index], "nextPageToken": next})))
}

fn harness() -> Harness {
    let world = FakeWorld::new();
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(BOB, world.ctx("bob"));
    let mut stranger = world.ctx("alice");
    stranger.tenant = world.other_tenant();
    auth.insert(STRANGER, stranger);
    let mut reader = world.ctx("alice");
    reader.scopes = [Scope::Read].into();
    auth.insert(READER, reader);
    let app = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    let creates = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Notify::new());
    let tokens = PageTokens::new(b"test-key").with_ttl(Duration::from_secs(60));
    let dummy = routes(creates.clone(), gate.clone());
    let router = apply(dummy, &app, tokens).with_state(app);
    Harness {
        world,
        router,
        creates,
        gate,
    }
}

struct Reply {
    status: StatusCode,
    headers: header::HeaderMap,
    bytes: Vec<u8>,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes).unwrap_or(Value::Null)
    }

    fn problem_code(&self) -> String {
        assert_eq!(
            self.headers[header::CONTENT_TYPE],
            "application/problem+json"
        );
        self.json()["code"].as_str().unwrap().to_owned()
    }
}

impl Harness {
    async fn send(&self, request: Request<Body>) -> Reply {
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            bytes: bytes.to_vec(),
        }
    }

    fn creates(&self) -> usize {
        self.creates.load(Ordering::SeqCst)
    }

    /// Waits until `/v1/slow` has started `n` times.
    async fn wait_for_creates(&self, n: usize) {
        while self.creates() < n {
            tokio::task::yield_now().await;
        }
    }

    /// Waits until a finished response is stored.
    async fn wait_for_stored(&self) {
        while self.world.uow.state().await.idempotency.entries.is_empty() {
            tokio::task::yield_now().await;
        }
    }
}

fn post_json(path: &str, token: &str, key: Option<&str>, body: &str) -> Request<Body> {
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(key) = key {
        builder = builder.header(IDEMPOTENCY_KEY, key);
    }
    builder.body(Body::from(body.to_owned())).unwrap()
}

fn get_req(path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut builder = Request::builder()
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {ALICE}"));
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::empty()).unwrap()
}

// --- Idempotency-Key ---

#[tokio::test]
async fn a_retried_create_runs_once_and_replays_the_same_response() {
    let h = harness();
    let first = h
        .send(post_json("/v1/things", ALICE, Some("k1"), r#"{"a":1}"#))
        .await;
    let second = h
        .send(post_json("/v1/things", ALICE, Some("k1"), r#"{"a":1}"#))
        .await;
    assert_eq!(h.creates(), 1);
    assert_eq!(first.status, StatusCode::CREATED);
    assert_eq!(second.status, StatusCode::CREATED);
    assert_eq!(first.bytes, second.bytes);
    assert_eq!(second.headers[header::CONTENT_TYPE], "application/json");
    for name in [header::ETAG, header::LOCATION] {
        assert_eq!(first.headers[&name], second.headers[&name], "{name}");
    }
    assert_eq!(second.headers[header::ETAG], "\"v1\"");
    assert!(!second.headers.contains_key("x-unlisted"));
    assert_eq!(second.headers[idempotency::REPLAYED_HEADER], "true");
    assert!(!first.headers.contains_key(idempotency::REPLAYED_HEADER));
}

#[tokio::test]
async fn a_retry_while_the_first_request_runs_is_409_and_never_runs_twice() {
    let h = Arc::new(harness());
    let first = tokio::spawn({
        let h = h.clone();
        async move { h.send(post_json("/v1/slow", ALICE, Some("k1"), "{}")).await }
    });
    h.wait_for_creates(1).await;

    let retry = h.send(post_json("/v1/slow", ALICE, Some("k1"), "{}")).await;
    assert_eq!(retry.status, StatusCode::CONFLICT);
    assert_eq!(retry.problem_code(), "conflict");
    assert_eq!(retry.headers[header::RETRY_AFTER], "1");
    let other = h.send(post_json("/v1/slow", ALICE, Some("k1"), "[]")).await;
    assert_eq!(other.problem_code(), "idempotency_mismatch");

    h.gate.notify_one();
    let first = first.await.unwrap();
    assert_eq!(first.status, StatusCode::CREATED);
    let replay = h.send(post_json("/v1/slow", ALICE, Some("k1"), "{}")).await;
    assert_eq!(replay.bytes, first.bytes);
    assert_eq!(h.creates(), 1);
}

#[tokio::test]
async fn the_response_is_stored_even_when_the_client_hangs_up() {
    let h = Arc::new(harness());
    let first = tokio::spawn({
        let h = h.clone();
        async move { h.send(post_json("/v1/slow", ALICE, Some("k1"), "{}")).await }
    });
    h.wait_for_creates(1).await;
    first.abort();
    h.gate.notify_one();
    h.wait_for_stored().await;

    let retry = h.send(post_json("/v1/slow", ALICE, Some("k1"), "{}")).await;
    assert_eq!(retry.status, StatusCode::CREATED);
    assert_eq!(retry.headers[idempotency::REPLAYED_HEADER], "true");
    assert_eq!(h.creates(), 1);
}

#[tokio::test]
async fn read_only_tokens_neither_create_nor_replay() {
    let h = harness();
    h.send(post_json("/v1/things", ALICE, Some("k1"), "{}"))
        .await;
    let reply = h
        .send(post_json("/v1/things", READER, Some("k1"), "{}"))
        .await;
    assert_eq!(reply.status, StatusCode::FORBIDDEN);
    assert_eq!(reply.problem_code(), "insufficient_scope");
    assert_eq!(h.creates(), 1);
}

#[tokio::test]
async fn reusing_a_key_with_another_body_is_422() {
    let h = harness();
    h.send(post_json("/v1/things", ALICE, Some("k1"), r#"{"a":1}"#))
        .await;
    let reply = h
        .send(post_json("/v1/things", ALICE, Some("k1"), r#"{"a":2}"#))
        .await;
    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(reply.problem_code(), "idempotency_mismatch");
    assert_eq!(h.creates(), 1);
}

#[tokio::test]
async fn keys_are_scoped_to_the_caller_and_tenant() {
    let h = harness();
    for token in [ALICE, BOB, STRANGER] {
        let reply = h
            .send(post_json("/v1/things", token, Some("k1"), "{}"))
            .await;
        assert_eq!(reply.status, StatusCode::CREATED);
    }
    assert_eq!(h.creates(), 3);
}

#[tokio::test]
async fn requests_without_a_key_always_run() {
    let h = harness();
    h.send(post_json("/v1/things", ALICE, None, "{}")).await;
    h.send(post_json("/v1/things", ALICE, None, "{}")).await;
    assert_eq!(h.creates(), 2);
    assert!(h.world.uow.state().await.idempotency.entries.is_empty());
}

#[tokio::test]
async fn errors_and_oversized_responses_are_not_stored() {
    let h = harness();
    for _ in 0..2 {
        let reply = h.send(post_json("/v1/fail", ALICE, Some("e"), "{}")).await;
        assert_eq!(reply.status, StatusCode::CONFLICT);
        let reply = h.send(post_json("/v1/big", ALICE, Some("b"), "{}")).await;
        assert_eq!(reply.status, StatusCode::OK);
        assert!(!reply.headers.contains_key(idempotency::REPLAYED_HEADER));
        assert!(reply.bytes.len() > 64 * 1024);
    }
    let idempotency = h.world.uow.state().await.idempotency;
    assert!(idempotency.entries.is_empty());
    assert!(
        idempotency.claims.is_empty(),
        "failed requests release their key"
    );
}

#[tokio::test]
async fn stored_responses_expire_after_the_ttl() {
    let h = harness();
    h.send(post_json("/v1/things", ALICE, Some("k1"), "{}"))
        .await;
    h.world
        .clock
        .advance(h.world.services.settings.idempotency_ttl);
    h.send(post_json("/v1/things", ALICE, Some("k1"), "{}"))
        .await;
    assert_eq!(h.creates(), 2);
}

#[tokio::test]
async fn uploads_ignore_the_header() {
    let h = harness();
    let path = "/v1/files?uploadType=media&name=a.json";
    h.send(post_json(path, ALICE, Some("u"), "{}")).await;
    h.send(post_json(path, ALICE, Some("u"), "{}")).await;
    assert_eq!(h.creates(), 2);
    assert!(h.world.uow.state().await.idempotency.entries.is_empty());
}

#[tokio::test]
async fn keyed_requests_need_authentication_and_a_valid_key() {
    let h = harness();
    let reply = h
        .send(post_json("/v1/things", "unknown", Some("k1"), "{}"))
        .await;
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED);
    let reply = h
        .send(post_json("/v1/things", ALICE, Some("bad key"), "{}"))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(h.creates(), 0);
}

// --- ETag, If-None-Match, If-Match ---

#[tokio::test]
async fn reads_answer_304_when_the_tag_matches() {
    let h = harness();
    let tag = current_tag().to_string();
    let reply = h.send(get_req("/v1/things/one", &[])).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[header::ETAG], tag.as_str());

    let weak = format!("\"other\", W/{tag}");
    let reply = h
        .send(get_req("/v1/things/one", &[("if-none-match", &weak)]))
        .await;
    assert_eq!(reply.status, StatusCode::NOT_MODIFIED);
    assert_eq!(reply.bytes, Vec::<u8>::new());
    assert_eq!(reply.headers[header::ETAG], tag.as_str());

    let reply = h
        .send(get_req("/v1/things/one", &[("if-none-match", "\"old\"")]))
        .await;
    assert_eq!(reply.status, StatusCode::OK);
}

#[tokio::test]
async fn reads_with_a_failing_if_match_answer_412() {
    let h = harness();
    let reply = h
        .send(get_req("/v1/things/one", &[("if-match", "\"old\"")]))
        .await;
    assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(reply.problem_code(), "precondition_failed");
}

#[tokio::test]
async fn malformed_conditions_are_400() {
    let h = harness();
    let reply = h
        .send(get_req("/v1/things/one", &[("if-none-match", "unquoted")]))
        .await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.problem_code(), "invalid_request");
}

#[tokio::test]
async fn stale_updates_answer_412_and_current_ones_apply() {
    let h = harness();
    let patch = |if_match: Option<String>| {
        let mut builder = Request::builder().method(Method::PATCH).uri("/v1/things");
        if let Some(value) = if_match {
            builder = builder.header(header::IF_MATCH, value);
        }
        builder.body(Body::empty()).unwrap()
    };
    let reply = h.send(patch(Some("\"stale\"".into()))).await;
    assert_eq!(reply.status, StatusCode::PRECONDITION_FAILED);
    assert_eq!(reply.problem_code(), "precondition_failed");
    let reply = h.send(patch(Some(current_tag().to_string()))).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
    let reply = h.send(patch(None)).await;
    assert_eq!(reply.status, StatusCode::NO_CONTENT);
}

// --- fields= ---

#[tokio::test]
async fn fields_select_properties() {
    let h = harness();
    let reply = h.send(get_req("/v1/things/one?fields=id,name", &[])).await;
    assert_eq!(reply.json(), json!({"id": "one", "name": "Thing"}));
    let reply = h.send(get_req("/v1/things/one?fields=id(", &[])).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
}

// --- page tokens ---

async fn page(h: &Harness, token: Option<&str>, bearer: &str) -> Reply {
    let path = match token {
        Some(t) => format!("/v1/list?pageToken={t}"),
        None => "/v1/list".to_owned(),
    };
    let request = Request::builder()
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {bearer}"))
        .body(Body::empty())
        .unwrap();
    h.send(request).await
}

#[tokio::test]
async fn following_page_tokens_walks_every_item_once() {
    let h = harness();
    let mut seen = Vec::new();
    let mut token: Option<String> = None;
    loop {
        let body = page(&h, token.as_deref(), ALICE).await.json();
        seen.extend(body["items"].as_array().unwrap().iter().cloned());
        match body["nextPageToken"].as_str() {
            Some(next) => token = Some(next.to_owned()),
            None => break,
        }
    }
    assert_eq!(seen, vec![json!(0), json!(1), json!(2)]);
}

#[tokio::test]
async fn a_tampered_page_token_is_400_problem_json() {
    let h = harness();
    let token = page(&h, None, ALICE).await.json()["nextPageToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut bytes = token.into_bytes();
    bytes[2] = if bytes[2] == b'0' { b'1' } else { b'0' };
    let tampered = String::from_utf8(bytes).unwrap();
    let reply = page(&h, Some(&tampered), ALICE).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(reply.problem_code(), "invalid_request");
}

#[tokio::test]
async fn page_tokens_do_not_cross_tenants_and_expire() {
    let h = harness();
    let token = page(&h, None, ALICE).await.json()["nextPageToken"]
        .as_str()
        .unwrap()
        .to_owned();
    let reply = page(&h, Some(&token), STRANGER).await;
    assert_eq!(reply.status, StatusCode::BAD_REQUEST);

    h.world.clock.advance(Duration::from_secs(60));
    let reply = page(&h, Some(&token), ALICE).await;
    assert_eq!(reply.status, StatusCode::GONE);
    assert_eq!(reply.problem_code(), "cursor_expired");
}

/// Regression (RUSTSEC-2026-0650): `serde_json` read a string under its private key for raw values
/// as JSON of its own, with the nesting limit starting again at each level, so a small body
/// overflowed the stack and ended the process. Without the fix this test aborts.
#[test]
fn json_nested_through_raw_values_is_refused() {
    let mut nested = "1".to_owned();
    for _ in 0..400 {
        let (open, close) = ("[".repeat(120), "]".repeat(120));
        let text = format!("{open}{nested}{close}")
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        if text.len() > 64 * 1024 * 1024 {
            break;
        }
        nested = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }
    assert!(serde_json::from_str::<Value>(&nested).is_err());
}
