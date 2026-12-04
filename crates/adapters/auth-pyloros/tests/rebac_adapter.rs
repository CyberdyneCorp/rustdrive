//! The Pyloros `ReBAC` adapter against a scripted stand-in for Pyloros' relationship API:
//! token caching and refresh, request shapes, client-side limits and the error mapping. The
//! behavior against a real Pyloros is the contract suite (`rebac_contract.rs`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use rustdrive_application::ports::{Decision, LookupPage, RebacError, RebacPort};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_domain::{
    Access, BulkCheck, Check, Lookup, NodeId, ObjectRef, ObjectType, Relationship,
    RelationshipBatch, RelationshipOp, ScopedSubject, ShareRole, SubjectId, TenantId,
};
use secrecy::SecretString;
use serde_json::{Value, json};
use uuid::Uuid;

const T: TenantId = TenantId::from_uuid(Uuid::from_u128(0xA));
const USER: Uuid = Uuid::from_u128(0x5);

/// What the stand-in answers and what it was asked.
#[derive(Default)]
struct Pyloros {
    /// Status of the token endpoint (0 = 200).
    token_status: AtomicUsize,
    expires_in: AtomicU64,
    tokens_issued: AtomicUsize,
    /// Tokens the API answers 401 to.
    revoked: Mutex<Vec<String>>,
    /// The API's answer: status and body.
    reply: Mutex<Option<(u16, Value)>>,
    delay: Mutex<Duration>,
    /// How long the API holds the body back after sending the headers.
    body_stall: Mutex<Duration>,
    /// Path, bearer token and body of every API request.
    requests: Mutex<Vec<(String, String, Value)>>,
}

impl Pyloros {
    fn answer(&self, status: u16, body: Value) {
        *self.reply.lock().unwrap() = Some((status, body));
    }

    fn requests(&self) -> Vec<(String, String, Value)> {
        self.requests.lock().unwrap().clone()
    }

    fn tokens(&self) -> usize {
        self.tokens_issued.load(Ordering::SeqCst)
    }
}

async fn token(State(p): State<Arc<Pyloros>>, headers: HeaderMap, body: String) -> Response {
    assert!(headers.contains_key("authorization"), "client credentials");
    assert!(body.contains("grant_type=client_credentials"), "{body}");
    assert!(body.contains("rebac%3Acheck"), "{body}");
    let status = p.token_status.load(Ordering::SeqCst);
    if status != 0 {
        let status = StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap();
        return (status, "no").into_response();
    }
    let n = p.tokens_issued.fetch_add(1, Ordering::SeqCst) + 1;
    let expires_in = p.expires_in.load(Ordering::SeqCst);
    Json(json!({"access_token": format!("t{n}"), "token_type": "Bearer", "expires_in": expires_in}))
        .into_response()
}

async fn api(
    State(p): State<Arc<Pyloros>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let bearer = headers["authorization"]
        .to_str()
        .unwrap()
        .trim_start_matches("Bearer ")
        .to_owned();
    p.requests
        .lock()
        .unwrap()
        .push((uri.path().to_owned(), bearer.clone(), body));
    let delay = *p.delay.lock().unwrap();
    tokio::time::sleep(delay).await;
    if p.revoked.lock().unwrap().contains(&bearer) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let (status, body) = p
        .reply
        .lock()
        .unwrap()
        .clone()
        .unwrap_or((204, Value::Null));
    let status = StatusCode::from_u16(status).unwrap();
    let stall = *p.body_stall.lock().unwrap();
    if body.is_null() {
        status.into_response()
    } else if stall.is_zero() {
        (status, Json(body)).into_response()
    } else {
        stalled(status, &body, stall)
    }
}

/// Sends the headers at once and the body only after `stall`.
fn stalled(status: StatusCode, body: &Value, stall: Duration) -> Response {
    let bytes = axum::body::Bytes::from(body.to_string());
    let late = futures::stream::once(async move {
        tokio::time::sleep(stall).await;
        Ok::<_, std::convert::Infallible>(bytes)
    });
    let headers = [("content-type", "application/json")];
    (status, headers, axum::body::Body::from_stream(late)).into_response()
}

async fn start() -> (Arc<Pyloros>, PylorosRebac) {
    let state = Arc::new(Pyloros {
        expires_in: AtomicU64::new(3600),
        ..Pyloros::default()
    });
    let base = "/api/v1/clients/me/rebac";
    let app = Router::new()
        .route("/api/v1/auth/oauth2/token", post(token))
        .route(&format!("{base}/check"), post(api))
        .route(&format!("{base}/check/bulk"), post(api))
        .route(&format!("{base}/lookup-resources"), post(api))
        .route(&format!("{base}/relationships/batch"), post(api))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut config = PylorosRebacConfig::new(&url, "rustdrive-service", SecretString::from("s"));
    config.request_timeout = Duration::from_millis(300);
    config.write_timeout = Duration::from_millis(300);
    (state, PylorosRebac::new(config).unwrap())
}

fn file(n: u128) -> ObjectRef {
    ObjectRef::file(T, NodeId::from_uuid(Uuid::from_u128(n)))
}

fn check(user: &str) -> Check {
    Check::new(T, SubjectId::new(user), Access::Write, file(1)).unwrap()
}

fn user() -> String {
    USER.to_string()
}

fn lookup() -> Lookup {
    Lookup::new(T, SubjectId::new(user()), ObjectType::Folder, Access::Read)
}

#[tokio::test]
async fn a_check_sends_the_documented_request() {
    let (p, rebac) = start().await;
    p.answer(200, json!({"allowed": true}));
    assert_eq!(rebac.check(&check(&user())).await, Ok(Decision::Allowed));
    p.answer(200, json!({"allowed": false}));
    assert_eq!(rebac.check(&check(&user())).await, Ok(Decision::Denied));
    let (path, _, body) = p.requests()[0].clone();
    assert_eq!(path, "/api/v1/clients/me/rebac/check");
    assert_eq!(
        body,
        json!({
            "user_id": user(),
            "object": {"type": "file", "id": Uuid::from_u128(1).to_string()},
            "permission": "write",
        })
    );
}

#[tokio::test]
async fn the_token_is_fetched_once_and_reused() {
    let (p, rebac) = start().await;
    p.answer(200, json!({"allowed": true}));
    for _ in 0..3 {
        rebac.check(&check(&user())).await.unwrap();
    }
    assert_eq!(p.tokens(), 1);
    assert!(p.requests().iter().all(|(_, token, _)| token == "t1"));
}

#[tokio::test]
async fn an_expiring_token_is_refreshed_before_use() {
    let (p, rebac) = start().await;
    p.expires_in.store(0, Ordering::SeqCst);
    p.answer(200, json!({"allowed": true}));
    rebac.check(&check(&user())).await.unwrap();
    rebac.check(&check(&user())).await.unwrap();
    assert_eq!(p.tokens(), 2);
}

#[tokio::test]
async fn a_refused_token_is_replaced_and_the_call_retried_once() {
    let (p, rebac) = start().await;
    p.answer(200, json!({"allowed": true}));
    rebac.check(&check(&user())).await.unwrap();
    p.revoked.lock().unwrap().push("t1".into());
    assert_eq!(rebac.check(&check(&user())).await, Ok(Decision::Allowed));
    assert_eq!(p.tokens(), 2);
    let tokens: Vec<String> = p.requests().into_iter().map(|(_, t, _)| t).collect();
    assert_eq!(tokens, ["t1", "t1", "t2"]);

    // A token refused again is a configuration problem, not an outage.
    p.revoked.lock().unwrap().push("t2".into());
    p.revoked.lock().unwrap().push("t3".into());
    assert!(matches!(
        rebac.check(&check(&user())).await,
        Err(RebacError::Rejected(_))
    ));
}

#[tokio::test]
async fn token_endpoint_failures_fail_closed() {
    let (p, rebac) = start().await;
    p.token_status.store(503, Ordering::SeqCst);
    assert!(matches!(
        rebac.check(&check(&user())).await,
        Err(RebacError::Unavailable(_))
    ));
    p.token_status.store(401, Ordering::SeqCst);
    assert!(matches!(
        rebac.check(&check(&user())).await,
        Err(RebacError::Rejected(_))
    ));
    assert!(p.requests().is_empty(), "no API call without a token");
}

#[tokio::test]
async fn an_undecided_or_failing_check_is_unavailable_never_a_decision() {
    let (p, rebac) = start().await;
    for status in [503, 500, 502, 429] {
        p.answer(status, json!({"type": "about:blank", "title": "Relationship decision unavailable", "detail": "Relationship decision unavailable", "status": status}));
        assert!(
            matches!(
                rebac.check(&check(&user())).await,
                Err(RebacError::Unavailable(_))
            ),
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_slow_answer_times_out_as_unavailable() {
    let (p, rebac) = start().await;
    p.answer(200, json!({"allowed": true}));
    *p.delay.lock().unwrap() = Duration::from_secs(2);
    let err = rebac.check(&check(&user())).await.unwrap_err();
    assert!(matches!(err, RebacError::Unavailable(_)), "{err}");
}

#[tokio::test]
async fn a_stalled_body_times_out_as_unavailable() {
    let (p, rebac) = start().await;
    p.answer(200, json!({"allowed": true}));
    *p.body_stall.lock().unwrap() = Duration::from_secs(30);
    let started = tokio::time::Instant::now();
    let err = rebac.check(&check(&user())).await.unwrap_err();
    assert!(matches!(err, RebacError::Unavailable(_)), "{err}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "bounded by the request timeout"
    );

    p.answer(200, json!({"results": [{"allowed": true}]}));
    let items = vec![(file(1), Access::Read)];
    let bulk = BulkCheck::new(T, SubjectId::new(user()), items).unwrap();
    assert!(matches!(
        rebac.check_bulk(&bulk).await,
        Err(RebacError::Unavailable(_))
    ));
    p.answer(200, json!({"objects": [], "next_cursor": null}));
    assert!(matches!(
        rebac
            .lookup_resources(&lookup(), &LookupPage::first(10))
            .await,
        Err(RebacError::Unavailable(_))
    ));
}

#[tokio::test]
async fn validation_errors_are_rejected_with_the_reason() {
    let (p, rebac) = start().await;
    p.answer(
        422,
        json!({"type": "about:blank", "title": "Unknown object type or permission", "detail": "Unknown object type or permission", "status": 422}),
    );
    let err = rebac.check(&check(&user())).await.unwrap_err();
    let RebacError::Rejected(reason) = err else {
        panic!("{err:?}")
    };
    assert!(
        reason.contains("Unknown object type or permission"),
        "{reason}"
    );
    p.answer(409, json!({"detail": "Install a relationship model first"}));
    assert!(matches!(
        rebac.check(&check(&user())).await,
        Err(RebacError::Rejected(_))
    ));
}

#[tokio::test]
async fn a_user_that_is_not_a_uuid_is_rejected_without_a_call() {
    let (p, rebac) = start().await;
    assert!(matches!(
        rebac.check(&check("alice")).await,
        Err(RebacError::Rejected(_))
    ));
    assert_eq!(p.requests(), []);
    assert_eq!(p.tokens(), 0);
}

#[tokio::test]
async fn a_bulk_check_maps_each_result_in_order() {
    let (p, rebac) = start().await;
    p.answer(
        200,
        json!({"results": [{"allowed": true}, {"error": "unavailable"}, {"allowed": false}]}),
    );
    let items = vec![
        (file(1), Access::Read),
        (file(2), Access::Manage),
        (file(3), Access::Comment),
    ];
    let bulk = BulkCheck::new(T, SubjectId::new(user()), items).unwrap();
    assert_eq!(
        rebac.check_bulk(&bulk).await,
        Ok(vec![
            Decision::Allowed,
            Decision::Undetermined,
            Decision::Denied
        ])
    );
    let (path, _, body) = p.requests()[0].clone();
    assert_eq!(path, "/api/v1/clients/me/rebac/check/bulk");
    assert_eq!(body["user_id"], json!(user()));
    assert_eq!(
        body["checks"][1],
        json!({"object": {"type": "file", "id": Uuid::from_u128(2).to_string()}, "permission": "manage"})
    );

    p.answer(200, json!({"results": [{"allowed": true}]}));
    assert!(
        matches!(
            rebac.check_bulk(&bulk).await,
            Err(RebacError::Unavailable(_))
        ),
        "a short answer is never read as decisions"
    );
}

#[tokio::test]
async fn lookups_send_the_page_and_return_the_cursor() {
    let (p, rebac) = start().await;
    let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
    p.answer(
        200,
        json!({"objects": [a.to_string(), "not-a-uuid", b.to_string()], "next_cursor": b.to_string()}),
    );
    let page = rebac
        .lookup_resources(&lookup(), &LookupPage::after(a.to_string(), 1000))
        .await
        .unwrap();
    let folder = |id| ObjectRef::folder(T, NodeId::from_uuid(id));
    assert_eq!(page.objects, [folder(a), folder(b)]);
    assert_eq!(page.next, Some(b.to_string()));
    let (path, _, body) = p.requests()[0].clone();
    assert_eq!(path, "/api/v1/clients/me/rebac/lookup-resources");
    assert_eq!(
        body,
        json!({"user_id": user(), "type": "folder", "permission": "read", "limit": 1000, "cursor": a.to_string()})
    );

    p.answer(200, json!({"objects": [], "next_cursor": null}));
    let last = rebac
        .lookup_resources(&lookup(), &LookupPage::first(10))
        .await
        .unwrap();
    assert_eq!(last.next, None);
    assert!(p.requests()[1].2.get("cursor").is_none());
}

#[tokio::test]
async fn a_lookup_page_over_a_thousand_is_never_sent() {
    let (p, rebac) = start().await;
    let page = LookupPage {
        after: None,
        limit: 1001,
    };
    assert!(matches!(
        rebac.lookup_resources(&lookup(), &page).await,
        Err(RebacError::Rejected(_))
    ));
    assert_eq!(p.requests(), []);
}

#[tokio::test]
async fn a_lookup_past_the_walk_budget_is_unavailable() {
    let (p, rebac) = start().await;
    p.answer(503, json!({"detail": "Relationship decision unavailable"}));
    assert!(matches!(
        rebac
            .lookup_resources(&lookup(), &LookupPage::first(10))
            .await,
        Err(RebacError::Unavailable(_))
    ));
}

#[tokio::test]
async fn writes_post_one_batch_and_map_refusals() {
    let (p, rebac) = start().await;
    let viewer = ScopedSubject::caller(T, SubjectId::new(user()));
    let grant = Relationship::grant(file(1), ShareRole::Viewer, &viewer).unwrap();
    let batch = RelationshipBatch::new(vec![RelationshipOp::Write(grant)]).unwrap();
    assert_eq!(rebac.write(&batch).await, Ok(()));
    let (path, _, body) = p.requests()[0].clone();
    assert_eq!(path, "/api/v1/clients/me/rebac/relationships/batch");
    assert_eq!(body["writes"][0]["relation"], "viewer");
    assert_eq!(body["deletes"], json!([]));

    p.answer(
        422,
        json!({"detail": "Unknown relationship account", "operation": "writes", "index": 0}),
    );
    let err = rebac.write(&batch).await.unwrap_err();
    assert!(
        matches!(&err, RebacError::Rejected(r) if r.contains("writes[0]")),
        "{err:?}"
    );

    p.answer(503, json!({"detail": "storage unavailable"}));
    assert!(matches!(
        rebac.write(&batch).await,
        Err(RebacError::Unavailable(_))
    ));
}

#[tokio::test]
async fn an_unreachable_pyloros_is_unavailable() {
    // Nothing listens on a port of a freshly closed listener.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let rebac =
        PylorosRebac::new(PylorosRebacConfig::new(&url, "c", SecretString::from("s"))).unwrap();
    assert!(matches!(
        rebac.check(&check(&user())).await,
        Err(RebacError::Unavailable(_))
    ));
}
