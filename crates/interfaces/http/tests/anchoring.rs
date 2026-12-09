//! `/v1/admin/audit/anchoring` and the anchor step of `POST /v1/admin/audit/verify` (phase 6,
//! W2-ANCHOR): `rustdrive:admin`, `drive.admin.audit` and the admin role; audited changes;
//! anchors found on the (fake) gateway.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::audit::anchors::{anchor_body, anchor_tags};
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::fakes::{FakeAuthenticator, FakeSingletonLock, FakeWorld};
use rustdrive_application::ports::arweave::{DataItem, ItemData};
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{ArweavePort, Clock};
use rustdrive_domain::{
    AnchorState, AuditAnchor, Event, EventKind, EventSeq, NewEvent, Permission, Role, SubjectId,
    Winston,
};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ADMIN: &str = "admin-token";
/// The admin scope, but no `drive.admin.audit` permission.
const NO_PERMISSION: &str = "no-permission-token";
/// The admin scope and every permission, but the member role.
const NO_ROLE: &str = "no-role-token";
/// A member: no admin scope.
const MEMBER: &str = "member-token";

const ANCHORING: &str = "/v1/admin/audit/anchoring";

struct Fixture {
    world: FakeWorld,
    /// Arweave on, through the fake gateway.
    app: axum::Router,
    /// `arweave.mode` off.
    off: axum::Router,
}

/// A world whose tenant has 10 chained entries, signed at 5 and 10.
async fn fixture() -> Fixture {
    let world = FakeWorld::new();
    for seq in 1..=10 {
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
            batch: 5,
            checkpoints: CheckpointPolicy {
                every_entries: 5,
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId("rustdrive-audit".into()),
        },
    );
    writer.tick().await.unwrap();

    let auth = FakeAuthenticator::default();
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut no_permission = world.admin_ctx("dave");
    no_permission.permissions.remove(&Permission::AdminAudit);
    auth.insert(NO_PERMISSION, no_permission);
    let mut no_role = world.admin_ctx("erin");
    no_role.roles = BTreeSet::from([Role::Member]);
    auth.insert(NO_ROLE, no_role);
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
    let off = router(health, state);
    let app = rustdrive_http::publishing::layer(off.clone(), world.publishing());
    Fixture { world, app, off }
}

fn request(method: Method, path: &str, token: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {token}"));
    match body {
        Some(json) => builder
            .header("content-type", "application/json")
            .body(Body::from(json.to_string())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

async fn send(app: &axum::Router, req: Request<Body>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn put(f: &Fixture, token: &str, body: Value) -> (StatusCode, Value) {
    send(&f.app, request(Method::PUT, ANCHORING, token, Some(body))).await
}

/// Verifies from seq 11, past the last entry: `FakeKms` does not really sign, so the chain
/// passes only when no checkpoint is checked. The anchor step checks every checkpoint anyway.
async fn verify(app: &axum::Router, mut body: Value) -> (StatusCode, Value) {
    body["from"] = json!(11);
    let req = request(Method::POST, "/v1/admin/audit/verify", ADMIN, Some(body));
    send(app, req).await
}

/// Uploads the anchor of every signed checkpoint and records it confirmed, as the job would.
async fn anchor_all(f: &Fixture) {
    for checkpoint in f.world.audit.all_checkpoints() {
        let item = DataItem {
            tags: anchor_tags(checkpoint.tenant, checkpoint.seq),
            data: ItemData::Bytes(anchor_body(&checkpoint).unwrap()),
        };
        let submission = f.world.arweave.submit(vec![item]).await.unwrap();
        let anchor = AuditAnchor {
            tenant: checkpoint.tenant,
            checkpoint_seq: checkpoint.seq,
            state: AnchorState::Confirmed,
            item_id: submission.item_ids.first().cloned(),
            bundle_tx: submission.bundle_tx,
            cost: Winston::new(330),
            submitted_at: Some(f.world.clock.now()),
            confirmed_at: Some(f.world.clock.now()),
        };
        let state = f.world.uow.shared_state();
        let mut state = state.lock().await;
        let key = (anchor.tenant, anchor.checkpoint_seq);
        state.audit_anchors.anchors.insert(key, anchor);
    }
}

#[tokio::test]
async fn an_admin_reads_and_changes_the_setting() {
    let f = fixture().await;
    let (status, body) = send(&f.app, request(Method::GET, ANCHORING, ADMIN, None)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"enabled": false, "intervalMinutes": 60, "anchors": []})
    );

    let (status, body) = put(&f, ADMIN, json!({"enabled": true, "intervalMinutes": 30})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["intervalMinutes"], 30);
    assert_eq!(body["updatedBy"], "root");
    assert!(body["updatedAt"].is_string());

    let events = f
        .world
        .uow
        .events_of(EventKind::AuditAnchoringUpdated)
        .await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited, "the change is audited");
}

#[tokio::test]
async fn non_admins_get_403_and_the_setting_stays() {
    let f = fixture().await;
    let on = json!({"enabled": true, "intervalMinutes": 60});
    for (token, code) in [
        (MEMBER, "insufficient_scope"),
        (NO_PERMISSION, "forbidden"),
        (NO_ROLE, "forbidden"),
    ] {
        let (status, body) = put(&f, token, on.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
        assert_eq!(body["code"], code, "{token}");
        let (status, _) = send(&f.app, request(Method::GET, ANCHORING, token, None)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{token}");
    }
    let (_, body) = send(&f.app, request(Method::GET, ANCHORING, ADMIN, None)).await;
    assert_eq!(body["enabled"], false);
    let changes = f
        .world
        .uow
        .events_of(EventKind::AuditAnchoringUpdated)
        .await;
    assert_eq!(changes.len(), 0);
}

#[tokio::test]
async fn bad_intervals_and_unknown_fields_are_refused() {
    let f = fixture().await;
    for body in [
        json!({"enabled": true, "intervalMinutes": 14}),
        json!({"enabled": true, "intervalMinutes": 10081}),
    ] {
        let (status, problem) = put(&f, ADMIN, body).await;
        assert!(status.is_client_error(), "{status}");
        assert_eq!(problem["code"], "invalid_request", "{problem}");
    }
    let extra = json!({"enabled": true, "intervalMinutes": 60, "wallet": "x"});
    let (status, _) = put(&f, ADMIN, extra).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let changes = f
        .world
        .uow
        .events_of(EventKind::AuditAnchoringUpdated)
        .await;
    assert_eq!(changes.len(), 0);
}

#[tokio::test]
async fn anchors_are_listed_newest_first_page_by_page() {
    let f = fixture().await;
    anchor_all(&f).await;
    let first = format!("{ANCHORING}?pageSize=1");
    let (status, page) = send(&f.app, request(Method::GET, &first, ADMIN, None)).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["anchors"][0]["checkpointSeq"], 10);
    assert_eq!(page["anchors"][0]["state"], "confirmed");
    assert_eq!(page["anchors"][0]["cost"], "330");
    assert_eq!(page["anchors"][0]["itemId"].as_str().unwrap().len(), 43);
    let token = page["nextPageToken"].as_str().unwrap();
    let next = format!("{ANCHORING}?pageSize=1&pageToken={token}");
    let (_, rest) = send(&f.app, request(Method::GET, &next, ADMIN, None)).await;
    assert_eq!(rest["anchors"][0]["checkpointSeq"], 5);
    assert!(rest.get("nextPageToken").is_none());
}

#[tokio::test]
async fn verify_checks_the_anchors_once_anchoring_is_on() {
    let f = fixture().await;
    anchor_all(&f).await;
    let (_, report) = verify(&f.app, json!({})).await;
    assert_eq!(report["ok"], true, "{report}");
    assert!(report.get("anchors").is_none(), "anchoring is off");

    put(&f, ADMIN, json!({"enabled": true, "intervalMinutes": 60})).await;
    let (status, report) = verify(&f.app, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(
        report["anchors"],
        json!({"status": "ok", "checked": 2, "mismatched": [], "missing": []})
    );
    let (_, report) = verify(&f.app, json!({"anchors": false})).await;
    assert!(report.get("anchors").is_none());
}

#[tokio::test]
async fn an_anchor_that_disagrees_fails_verification_naming_its_seq() {
    let f = fixture().await;
    anchor_all(&f).await;
    // An anchor of seq 5 whose head differs from the local checkpoint's.
    let mut forged = f.world.audit.all_checkpoints()[0].clone();
    forged.entry_hash = vec![0; 32];
    let item = DataItem {
        tags: anchor_tags(forged.tenant, forged.seq),
        data: ItemData::Bytes(anchor_body(&forged).unwrap()),
    };
    f.world.arweave.submit(vec![item]).await.unwrap();
    let (_, report) = verify(&f.app, json!({"anchors": true})).await;
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(report["anchors"]["status"], "failed");
    assert_eq!(report["anchors"]["mismatched"], json!([5]));
    assert!(
        report["firstFailedSeq"].is_null(),
        "the chain itself is intact"
    );
}

#[tokio::test]
async fn a_lost_anchor_is_missing() {
    let f = fixture().await;
    anchor_all(&f).await;
    let lost = f.world.arweave.items()[1].id.clone();
    f.world.arweave.forget(&lost);
    let (_, report) = verify(&f.app, json!({"anchors": true})).await;
    assert_eq!(report["ok"], false);
    assert_eq!(report["anchors"]["missing"], json!([10]));
}

#[tokio::test]
async fn an_unreachable_gateway_or_arweave_off_is_unchecked_not_a_pass() {
    let f = fixture().await;
    anchor_all(&f).await;
    put(&f, ADMIN, json!({"enabled": true, "intervalMinutes": 60})).await;
    f.world.arweave.go_down();
    let (_, report) = verify(&f.app, json!({})).await;
    assert_eq!(report["anchors"]["status"], "unchecked", "{report}");
    assert_eq!(report["anchors"]["checked"], 0);
    assert_eq!(report["ok"], true, "the chain alone decides `ok`");

    f.world.arweave.come_back();
    let (_, report) = verify(&f.off, json!({})).await;
    assert_eq!(report["anchors"]["status"], "unchecked");
}

#[tokio::test]
async fn verify_without_the_permission_is_403() {
    let f = fixture().await;
    let req = request(
        Method::POST,
        "/v1/admin/audit/verify",
        NO_PERMISSION,
        Some(json!({"anchors": true})),
    );
    let (status, body) = send(&f.app, req).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["code"], "forbidden");
}
