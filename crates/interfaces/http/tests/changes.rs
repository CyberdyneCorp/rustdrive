//! `/v1/changes`: signed cursors, resume in commit order, the drive filter, read-time
//! authorization and 410 for cursors past the retention window.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::tenancy::TenantRouter;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::UnitOfWork;
use rustdrive_application::fakes::{FakeAuthenticator, FakeSingletonLock, FakeWorld};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::usecases::changes::purge::{EventPurge, GRACE};
use rustdrive_domain::{EventKind, NewEvent, Node, Scope, SubjectId};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::Value;
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const READER: &str = "read-only-token";
const OUTSIDER: &str = "other-tenant-token";

struct Api {
    world: FakeWorld,
    app: axum::Router,
}

fn api() -> Api {
    let world = FakeWorld::new();
    let app = app(&world, world.services.settings.event_retention);
    Api { world, app }
}

/// A router over `world` whose feed keeps events for `retention`. Every router signs cursors
/// with the same key, like the nodes of one cluster.
fn app(world: &FakeWorld, retention: Duration) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    let mut reader = world.ctx("alice");
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    let mut outsider = world.ctx("alice");
    outsider.tenant = world.other_tenant();
    auth.insert(OUTSIDER, outsider);
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let mut services = world.services.clone();
    services.settings.event_retention = retention;
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(services)),
    };
    router_with_page_tokens(health, state, PageTokens::new(b"changes-test-key"))
}

impl Api {
    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(Method::GET)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let res = self.app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn start(&self, token: &str) -> String {
        let (status, body) = self.get("/v1/changes/start-cursor", token).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["cursor"].as_str().unwrap().to_owned()
    }

    async fn changes(&self, query: &str, token: &str) -> (StatusCode, Value) {
        self.get(&format!("/v1/changes?{query}"), token).await
    }

    async fn rename(&self, node: &Node, to: &str) {
        let event = NewEvent::new(
            self.world.tenant(),
            EventKind::FileRenamed,
            Some(SubjectId::new("alice")),
        )
        .node(node)
        .change("name", "old", to);
        let mut tx = self.world.uow.begin().await.unwrap();
        tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
    }
}

fn names(body: &Value) -> Vec<String> {
    body["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["fields"]["name"]["new"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_client_resumes_from_its_cursor_and_gets_the_changes_in_order() {
    let api = api();
    let (drive, root) = api.world.personal_drive("alice").await;
    api.rename(&root, "before").await;
    let cursor = api.start(READER).await;
    for n in 0..5 {
        api.rename(&root, &format!("n{n}")).await;
    }

    let (status, body) = api.changes(&format!("cursor={cursor}"), READER).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(names(&body), ["n0", "n1", "n2", "n3", "n4"]);
    let first = &body["changes"][0];
    assert_eq!(first["kind"], "file.renamed");
    assert_eq!(first["fileId"], root.id.to_string());
    assert_eq!(first["driveId"], drive.id.to_string());
    assert_eq!(first["actor"], "alice");
    assert!(first["at"].is_string());

    let (_, again) = api.changes(&format!("cursor={cursor}"), READER).await;
    assert_eq!(
        names(&again),
        names(&body),
        "the same cursor gives the same changes"
    );

    let next = body["nextCursor"].as_str().unwrap();
    let (status, rest) = api.changes(&format!("cursor={next}"), READER).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(names(&rest), Vec::<String>::new());
    assert!(rest["nextCursor"].is_string());
}

#[tokio::test]
async fn pages_follow_next_cursor() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let mut cursor = api.start(ALICE).await;
    for n in 0..3 {
        api.rename(&root, &format!("n{n}")).await;
    }
    let mut seen = Vec::new();
    let mut up_to_date = Vec::new();
    for _ in 0..3 {
        let (_, body) = api
            .changes(&format!("cursor={cursor}&pageSize=2"), ALICE)
            .await;
        seen.extend(names(&body));
        up_to_date.push(body["upToDate"].as_bool().unwrap());
        cursor = body["nextCursor"].as_str().unwrap().to_owned();
    }
    assert_eq!(seen, ["n0", "n1", "n2"]);
    assert_eq!(
        up_to_date,
        [false, true, true],
        "only the full page has more"
    );
}

#[tokio::test]
async fn other_users_drives_stay_invisible_and_a_foreign_drive_filter_is_404() {
    let api = api();
    let (mine, root) = api.world.personal_drive("alice").await;
    let (theirs, theirs_root) = api.world.personal_drive("bob").await;
    let cursor = api.start(ALICE).await;
    api.rename(&theirs_root, "secret").await;
    api.rename(&root, "mine").await;

    let (_, body) = api.changes(&format!("cursor={cursor}"), ALICE).await;
    assert_eq!(names(&body), ["mine"]);
    let (_, body) = api
        .changes(&format!("cursor={cursor}&driveId={}", mine.id), ALICE)
        .await;
    assert_eq!(names(&body), ["mine"]);

    let (status, body) = api
        .changes(&format!("cursor={cursor}&driveId={}", theirs.id), ALICE)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["code"], "not_found");
    assert_eq!(
        api.world.uow.events_of(EventKind::AuthzDenied).await.len(),
        1
    );
}

#[tokio::test]
async fn a_cursor_past_the_retention_window_is_410() {
    let api = api();
    let cursor = api.start(ALICE).await;
    let retention = api.world.services.settings.event_retention;

    api.world
        .clock
        .advance(retention.checked_sub(Duration::from_secs(1)).unwrap());
    let (status, body) = api.changes(&format!("cursor={cursor}"), ALICE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fresh = body["nextCursor"].as_str().unwrap().to_owned();

    api.world.clock.advance(Duration::from_secs(1));
    let (status, body) = api.changes(&format!("cursor={cursor}"), ALICE).await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(body["code"], "cursor_expired");
    let (status, _) = api.changes(&format!("cursor={fresh}"), ALICE).await;
    assert_eq!(status, StatusCode::OK, "each response renews the cursor");
}

/// Regression: paging through an old backlog used to re-sign the page's position with a fresh
/// expiry, so a cursor could outlive the events after it and resume across a purge with a 200
/// and a silent gap.
#[tokio::test]
async fn a_backlog_cursor_expires_with_its_events_not_when_it_was_signed() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let start = api.start(ALICE).await;
    for n in 0..3 {
        api.rename(&root, &format!("n{n}")).await;
    }
    let retention = api.world.services.settings.event_retention;
    let day = Duration::from_hours(24);
    api.world.clock.advance(retention.checked_sub(day).unwrap());
    let (status, body) = api
        .changes(&format!("cursor={start}&pageSize=1"), ALICE)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(names(&body), ["n0"]);
    let saved = body["nextCursor"].as_str().unwrap().to_owned();

    api.world.clock.advance(GRACE + 2 * day);
    let purge = EventPurge::new(api.world.uow.clone(), api.world.clock.clone(), retention);
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(purge.name()).await.unwrap().unwrap();
    purge.tick(guard.as_mut()).await.unwrap();
    assert_eq!(api.world.uow.state().await.events.events.len(), 0, "purged");

    let (status, body) = api.changes(&format!("cursor={saved}"), ALICE).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "cursor_expired");
}

#[tokio::test]
async fn lowering_the_retention_expires_cursors_signed_under_the_longer_one() {
    let api = api();
    let cursor = api.start(ALICE).await;
    api.world.clock.advance(Duration::from_hours(24 * 10));
    let (status, _) = api.changes(&format!("cursor={cursor}"), ALICE).await;
    assert_eq!(status, StatusCode::OK);

    let shorter = app(&api.world, Duration::from_hours(24 * 7));
    let req = Request::builder()
        .uri(format!("/v1/changes?cursor={cursor}"))
        .header("authorization", format!("Bearer {ALICE}"))
        .body(Body::empty())
        .unwrap();
    let res = shorter.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::GONE);
}

#[tokio::test]
async fn tampered_and_foreign_cursors_are_400() {
    let api = api();
    let cursor = api.start(ALICE).await;
    let mut tampered = cursor.clone().into_bytes();
    let last = tampered.last_mut().unwrap();
    *last = if *last == b'0' { b'1' } else { b'0' };
    let tampered = String::from_utf8(tampered).unwrap();

    for (query, token) in [
        (format!("cursor={tampered}"), ALICE),
        ("cursor=12".to_owned(), ALICE),
        (format!("cursor={cursor}"), OUTSIDER),
    ] {
        let (status, body) = api.changes(&query, token).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(body["code"], "invalid_request");
    }
    let (status, _) = api.changes("", ALICE).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the cursor is required");
}

#[tokio::test]
async fn the_feed_needs_a_token() {
    let api = api();
    let (status, _) = api.get("/v1/changes/start-cursor", "nope").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// Task 9.4: `scripts/smoke/changes.sh` runs the resume example of `docs/api/changes.md`
/// against this router served on a loopback port. Skipped without bash, curl and jq.
#[tokio::test]
async fn the_documented_resume_example_passes_the_smoke_script() {
    let missing = |tool: &&str| {
        std::process::Command::new(tool)
            .arg("--version")
            .output()
            .is_err()
    };
    if ["bash", "curl", "jq"].iter().any(missing) {
        eprintln!("skipped: needs bash, curl and jq");
        return;
    }
    let api = api();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(axum::serve(listener, api.app).into_future());

    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/smoke/changes.sh"
    );
    let output = tokio::process::Command::new("bash")
        .arg(script)
        .env("RUSTDRIVE_URL", &url)
        .env("RUSTDRIVE_TOKEN", ALICE)
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
