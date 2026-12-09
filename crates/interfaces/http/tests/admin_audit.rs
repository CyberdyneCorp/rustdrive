//! `/v1/admin/audit`: list, JSONL export and verify, behind `drive.admin.audit`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::fakes::{FakeAuthenticator, FakeSingletonLock, FakeWorld};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_domain::{Event, EventKind, EventSeq, NewEvent, Scope, SubjectId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::Value;
use tower::ServiceExt;

const AUDITOR: &str = "auditor-token";
/// Admin scope, but no `drive.admin.audit` permission.
const SCOPED_MEMBER: &str = "scoped-member-token";

struct Fixture {
    world: FakeWorld,
    app: axum::Router,
}

/// A world whose tenant has `entries` chained audit entries.
async fn fixture(entries: i64) -> Fixture {
    let world = FakeWorld::new();
    for seq in 1..=entries {
        let new = NewEvent::new(
            world.tenant(),
            EventKind::AuthzDenied,
            Some(SubjectId::new("eve")),
        )
        .field("target_kind", "node")
        .field("target", format!("n-{seq}"));
        world
            .audit
            .push_event(Event::stored(EventSeq(seq), world.clock.now(), new));
    }
    let writer = AuditWriter::new(
        world.audit.clone(),
        Arc::new(FakeSingletonLock::default()),
        world.kms.clone(),
        world.clock.clone(),
        WriterSettings {
            batch: 10,
            checkpoints: CheckpointPolicy::default(),
            signing_key: KmsKeyId("audit".into()),
        },
    );
    writer.tick().await.unwrap();

    let auth = FakeAuthenticator::default();
    auth.insert(AUDITOR, world.admin_ctx("root"));
    let mut member = world.ctx("bob");
    member.scopes.insert(Scope::Admin);
    auth.insert(SCOPED_MEMBER, member);
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    Fixture {
        app: router(health, state),
        world,
    }
}

fn get(path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn verify(token: &str, body: &str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri("/v1/admin/audit/verify")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

/// Status, content type and raw body.
async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, String, Vec<u8>) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let content_type = res
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, content_type, body)
}

async fn send_json(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let (status, _, body) = send(app, req).await;
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn list_pages_through_entries_with_hex_hashes() {
    let f = fixture(5).await;
    let (status, page) = send_json(&f.app, get("/v1/admin/audit?from=2&pageSize=2", AUDITOR)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let entries = page["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["seq"], 2);
    assert_eq!(entries[0]["action"], "authz.denied");
    assert_eq!(entries[0]["actor"], "eve");
    assert_eq!(entries[0]["target"], "node:n-2");
    assert_eq!(entries[0]["entryHash"].as_str().unwrap().len(), 64);
    assert_eq!(entries[1]["prevHash"], entries[0]["entryHash"]);

    let token = page["nextPageToken"].as_str().unwrap();
    let next = format!("/v1/admin/audit?from=2&pageSize=10&pageToken={token}");
    let (_, rest) = send_json(&f.app, get(&next, AUDITOR)).await;
    let seqs: Vec<_> = rest["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, [4, 5]);
    assert!(rest.get("nextPageToken").is_none());
}

#[tokio::test]
async fn export_streams_one_json_object_per_line() {
    let f = fixture(3).await;
    let (status, content_type, body) = send(&f.app, get("/v1/admin/audit/export", AUDITOR)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(content_type, "application/jsonl");
    let text = String::from_utf8(body).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert!(text.ends_with('\n'));
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"], i + 1);
        assert!(line["entryHash"].is_string());
    }
    let exported = f.world.uow.events_of(EventKind::AuditExported).await;
    assert_eq!(exported.len(), 1);
}

#[tokio::test]
async fn verify_reports_an_intact_chain_and_a_tampered_one() {
    let f = fixture(4).await;
    let (status, report) = send_json(&f.app, verify(AUDITOR, "{}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["entriesChecked"], 4);
    assert_eq!(report["checkedThrough"], 4);
    assert!(report.get("firstFailedSeq").unwrap().is_null());

    let mut edited = f.world.audit.entries()[1].clone();
    edited.action = "file.created".into();
    f.world.audit.tamper(edited);
    let (_, report) = send_json(&f.app, verify(AUDITOR, r#"{"from":1}"#)).await;
    assert_eq!(report["ok"], false);
    assert_eq!(report["firstFailedSeq"], 2);
    assert_eq!(report["checkedThrough"], 1);
}

#[tokio::test]
async fn every_endpoint_is_403_without_the_audit_permission() {
    let f = fixture(1).await;
    let requests = [
        get("/v1/admin/audit", SCOPED_MEMBER),
        get("/v1/admin/audit/export", SCOPED_MEMBER),
        verify(SCOPED_MEMBER, "{}"),
    ];
    for req in requests {
        let label = req.uri().to_string();
        let (status, problem) = send_json(&f.app, req).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{label}");
        assert_eq!(problem["code"], "forbidden", "{label}");
    }
    let denials = f.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 3, "each denial is audited");
}

#[tokio::test]
async fn a_page_token_is_bound_to_its_from_and_cannot_be_forged() {
    let f = fixture(5).await;
    let (_, page) = send_json(&f.app, get("/v1/admin/audit?from=2&pageSize=2", AUDITOR)).await;
    let token = page["nextPageToken"].as_str().unwrap();

    let moved = format!("/v1/admin/audit?from=1&pageSize=2&pageToken={token}");
    let (status, body) = send_json(&f.app, get(&moved, AUDITOR)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "invalid_request");

    let forged = "/v1/admin/audit?from=2&pageSize=2&pageToken=3";
    let (status, _) = send_json(&f.app, get(forged, AUDITOR)).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a bare repository cursor is refused"
    );
}
