//! The Pyloros entitlement directory against a scripted stand-in for Pyloros' entitlement
//! listing (quotas task 3.1): token scope, request shape, paging, each failure class.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use rustdrive_application::ports::{DirectoryError, EntitlementDirectory};
use rustdrive_auth_pyloros::{PylorosEntitlementDirectory, PylorosEntitlementsConfig};
use rustdrive_domain::{OrgId, PlanStatus};
use secrecy::SecretString;
use serde_json::{Value, json};
use uuid::Uuid;

const ORG: Uuid = Uuid::from_u128(0x0a);

#[derive(Default)]
struct Pyloros {
    tokens_issued: AtomicUsize,
    /// Answers 401 to the next listing once.
    reject_first: Mutex<bool>,
    /// The status every listing answers; 200 serves `grants` by page.
    status: Mutex<u16>,
    grants: Mutex<Vec<Value>>,
    /// Query and bearer of every listing.
    reads: Mutex<Vec<(BTreeMap<String, String>, String)>>,
    /// Status of the token endpoint, 200 when unset.
    token_status: Mutex<Option<u16>>,
}

async fn token(State(p): State<Arc<Pyloros>>, body: String) -> Response {
    assert!(body.contains("scope=entitlements%3Aread"), "{body}");
    if let Some(status) = *p.token_status.lock().unwrap() {
        return (StatusCode::from_u16(status).unwrap(), "{}").into_response();
    }
    let n = p.tokens_issued.fetch_add(1, Ordering::SeqCst) + 1;
    Json(json!({"access_token": format!("t{n}"), "expires_in": 300})).into_response()
}

async fn list(
    State(p): State<Arc<Pyloros>>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let bearer = headers["authorization"].to_str().unwrap().to_owned();
    p.reads.lock().unwrap().push((query.clone(), bearer));
    if std::mem::take(&mut *p.reject_first.lock().unwrap()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let status = *p.status.lock().unwrap();
    if status != 200 {
        return StatusCode::from_u16(status).unwrap().into_response();
    }
    let grants = p.grants.lock().unwrap().clone();
    let page: usize = query["page"].parse().unwrap();
    let size: usize = query["page_size"].parse().unwrap();
    let items: Vec<Value> = grants
        .iter()
        .skip((page - 1) * size)
        .take(size)
        .cloned()
        .collect();
    Json(json!({"entitlements": items, "page": page, "page_size": size, "total": grants.len()}))
        .into_response()
}

async fn setup() -> (Arc<Pyloros>, PylorosEntitlementDirectory) {
    let pyloros = Arc::new(Pyloros {
        status: Mutex::new(200),
        ..Pyloros::default()
    });
    let app = Router::new()
        .route("/api/v1/auth/oauth2/token", post(token))
        .route("/api/v1/admin/entitlements", get(list))
        .with_state(pyloros.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = PylorosEntitlementsConfig::new(
        &format!("http://{addr}/"),
        "rustdrive-service",
        SecretString::from("s3cret"),
    );
    (pyloros, PylorosEntitlementDirectory::new(config).unwrap())
}

fn grant(n: usize, plan: Option<&str>) -> Value {
    json!({
        "id": Uuid::from_u128(n as u128), "product_key": "rustdrive", "plan": plan,
        "token": "rustdrive:pro", "source": "admin", "status": "active", "external_ref": null,
        "user_id": null, "user_email": null, "organization_id": ORG, "organization_name": "Acme",
        "created_at": "2026-12-01T10:00:00Z", "updated_at": "2026-12-01T10:00:00.5Z",
        "expires_at": if n == 0 { json!("2027-01-01T00:00:00Z") } else { Value::Null },
        "revoked_at": null,
    })
}

fn org() -> OrgId {
    OrgId::new(ORG.to_string())
}

#[tokio::test]
async fn the_organizations_grants_are_read_page_by_page_with_an_entitlements_read_token() {
    let (pyloros, directory) = setup().await;
    let grants: Vec<Value> = (0..450).map(|n| grant(n, Some("pro"))).collect();
    *pyloros.grants.lock().unwrap() = grants;

    let read = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap();

    assert_eq!(directory.source(), PlanStatus::Entitled);
    assert_eq!(read.len(), 450);
    assert_eq!(read[0].plan, "pro");
    assert_eq!(
        read[0].organization_id.as_deref(),
        Some(ORG.to_string().as_str())
    );
    assert_eq!(
        read[0].expires_at,
        Some(time::macros::datetime!(2027-01-01 00:00 UTC))
    );
    let reads = pyloros.reads.lock().unwrap().clone();
    let pages: Vec<&str> = reads.iter().map(|(q, _)| q["page"].as_str()).collect();
    assert_eq!(pages, ["1", "2", "3"]);
    let (query, bearer) = &reads[0];
    assert_eq!(query["organization_id"], ORG.to_string());
    assert_eq!(query["product_key"], "rustdrive");
    assert_eq!(query["page_size"], "200");
    assert_eq!(bearer, "Bearer t1");
    assert_eq!(
        pyloros.tokens_issued.load(Ordering::SeqCst),
        1,
        "one token reused"
    );
}

#[tokio::test]
async fn a_null_plan_and_no_grants_read_back() {
    let (pyloros, directory) = setup().await;
    *pyloros.grants.lock().unwrap() = vec![grant(1, None)];
    let read = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap();
    assert_eq!(read[0].plan, "");
    pyloros.grants.lock().unwrap().clear();
    let none = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap();
    assert_eq!(none, Vec::new());
}

#[tokio::test]
async fn a_401_is_retried_once_with_a_fresh_token() {
    let (pyloros, directory) = setup().await;
    *pyloros.grants.lock().unwrap() = vec![grant(1, Some("pro"))];
    *pyloros.reject_first.lock().unwrap() = true;

    let read = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap();

    assert_eq!(read.len(), 1);
    let bearers: Vec<String> = pyloros
        .reads
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.1.clone())
        .collect();
    assert_eq!(bearers, ["Bearer t1", "Bearer t2"]);
}

#[tokio::test]
async fn each_failure_has_its_class() {
    for (status, reason) in [
        (401, "unauthorized"),
        (403, "unauthorized"),
        (429, "unavailable"),
        (500, "unavailable"),
        (503, "unavailable"),
    ] {
        let (pyloros, directory) = setup().await;
        *pyloros.status.lock().unwrap() = status;
        let err = directory
            .organization_entitlements(&org(), "rustdrive")
            .await
            .unwrap_err();
        assert_eq!(err.reason(), reason, "{status}: {err}");
        assert!(err.to_string().contains(&status.to_string()), "{err}");
    }
}

#[tokio::test]
async fn a_refused_token_request_is_unauthorized_and_an_unreachable_one_unavailable() {
    let (pyloros, directory) = setup().await;
    *pyloros.token_status.lock().unwrap() = Some(400);
    let err = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap_err();
    assert!(matches!(err, DirectoryError::Unauthorized(_)), "{err}");
    *pyloros.token_status.lock().unwrap() = Some(503);
    let err = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap_err();
    assert!(matches!(err, DirectoryError::Unavailable(_)), "{err}");

    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = closed.local_addr().unwrap();
    drop(closed);
    let config = PylorosEntitlementsConfig::new(
        &format!("http://{addr}"),
        "rustdrive-service",
        SecretString::from("s3cret"),
    );
    let unreachable = PylorosEntitlementDirectory::new(config).unwrap();
    let err = unreachable
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap_err();
    assert_eq!(err.reason(), "unavailable");
}

#[tokio::test]
async fn an_unreadable_answer_is_unavailable_and_a_non_uuid_organization_has_no_grants() {
    let (pyloros, directory) = setup().await;
    *pyloros.grants.lock().unwrap() = vec![json!({"id": 1})];
    let err = directory
        .organization_entitlements(&org(), "rustdrive")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unreadable"), "{err}");

    let none = directory
        .organization_entitlements(&OrgId::new("acme"), "rustdrive")
        .await
        .unwrap();
    assert_eq!(none, Vec::new());
    assert_eq!(
        pyloros.reads.lock().unwrap().len(),
        1,
        "no call for a non-UUID org"
    );
}
