//! `GET /v1/changes/watch` (phase 5, tasks 1.2–1.4): the SSE framing and headers, resume
//! from `Last-Event-ID` or `cursor`, message IDs that are feed cursors, the `kinds` filter,
//! errors before the stream opens (401, 400, 404, 410, 429, 503), keep-alives, checkpoints
//! past hidden changes, and the end of
//! every stream at shutdown.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::{Body, BodyDataStream};
use axum::http::{Request, Response, StatusCode};
use futures::StreamExt;
use http_body_util::BodyExt;
use rustdrive_application::UnitOfWork;
use rustdrive_application::fakes::{FakeAuthenticator, FakeEventBus, FakeWorld};
use rustdrive_application::ports::EventBus;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_domain::{EventKind, NewEvent, Node, Scope, SubjectId};
use rustdrive_http::watch::{WatchHub, WatchSettings};
use rustdrive_http::{ApiState, AppState, PageTokens, router_with_page_tokens};
use serde_json::Value;
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const READER: &str = "read-only-token";
const BOB: &str = "bob-token";

struct Api {
    world: FakeWorld,
    bus: Arc<FakeEventBus>,
    hub: WatchHub,
    app: axum::Router,
}

fn api() -> Api {
    api_with(WatchSettings::default())
}

fn api_with(settings: WatchSettings) -> Api {
    let world = FakeWorld::new();
    let bus = Arc::new(FakeEventBus::default());
    let hub = WatchHub::new(bus.clone(), settings);
    let app = rustdrive_http::watch::layer(router(&world), hub.clone());
    Api {
        world,
        bus,
        hub,
        app,
    }
}

/// The `/v1` router over `world`, without the watch layer. Every router signs cursors with the
/// same key, like the nodes of one cluster.
fn router(world: &FakeWorld) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    let mut reader = world.ctx("alice");
    reader.scopes = BTreeSet::from([Scope::Read]);
    auth.insert(READER, reader);
    auth.insert(BOB, world.ctx("bob"));
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    router_with_page_tokens(health, state, PageTokens::new(b"changes-test-key"))
}

/// One SSE message: its fields, or the comment of a keep-alive.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Message {
    id: Option<String>,
    data: Option<String>,
    retry: Option<String>,
    comment: bool,
}

impl Message {
    fn parse(block: &str) -> Self {
        let mut message = Self::default();
        for line in block.lines() {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value).to_owned();
            match field {
                "" => message.comment = true,
                "id" => message.id = Some(value),
                "data" => message.data = Some(value),
                "retry" => message.retry = Some(value),
                other => panic!("unexpected field {other:?}"),
            }
        }
        message
    }

    fn change(&self) -> Value {
        serde_json::from_str(self.data.as_deref().expect("a change")).unwrap()
    }
}

/// Reads messages off an open stream.
struct Reader {
    body: BodyDataStream,
    buffer: String,
}

impl Reader {
    fn new(res: Response<Body>) -> Self {
        Self {
            body: res.into_body().into_data_stream(),
            buffer: String::new(),
        }
    }

    /// The next message, or `None` once the stream ends.
    async fn next(&mut self) -> Option<Message> {
        loop {
            if let Some(end) = self.buffer.find("\n\n") {
                let block: String = self.buffer.drain(..end + 2).collect();
                return Some(Message::parse(block.trim_end()));
            }
            let chunk = self.body.next().await?.unwrap();
            self.buffer.push_str(std::str::from_utf8(&chunk).unwrap());
        }
    }

    /// The next message within two seconds.
    async fn soon(&mut self) -> Message {
        tokio::time::timeout(Duration::from_secs(2), self.next())
            .await
            .expect("a message in time")
            .expect("the stream is open")
    }

    /// The next change, skipping keep-alives.
    async fn change(&mut self) -> Message {
        loop {
            let message = self.soon().await;
            if !message.comment {
                return message;
            }
        }
    }

    /// Nothing but keep-alives for a while.
    async fn quiet(&mut self) {
        let got = tokio::time::timeout(Duration::from_millis(600), self.next()).await;
        assert!(got.is_err(), "expected nothing, got {got:?}");
    }
}

impl Api {
    async fn send(&self, path: &str, headers: &[(&str, &str)]) -> Response<Body> {
        let mut req = Request::get(path);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        self.app
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    /// Opens a stream as `token` and reads its `retry` line.
    async fn watch(&self, query: &str, token: &str, last_event_id: Option<&str>) -> Reader {
        let bearer = format!("Bearer {token}");
        let mut headers = vec![("authorization", bearer.as_str())];
        if let Some(id) = last_event_id {
            headers.push(("last-event-id", id));
        }
        let res = self
            .send(&format!("/v1/changes/watch?{query}"), &headers)
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        let mut reader = Reader::new(res);
        let first = reader.soon().await;
        assert_eq!(first.retry.as_deref(), Some("2000"), "{first:?}");
        reader
    }

    /// A refused stream's status and problem body.
    async fn refused(&self, query: &str, token: &str) -> (StatusCode, Value, Response<Body>) {
        let bearer = format!("Bearer {token}");
        let res = self
            .send(
                &format!("/v1/changes/watch?{query}"),
                &[("authorization", &bearer)],
            )
            .await;
        let status = res.status();
        let (parts, body) = res.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        let problem = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, problem, Response::from_parts(parts, Body::empty()))
    }

    async fn get_json(&self, path: &str) -> Value {
        let res = self
            .send(path, &[("authorization", &format!("Bearer {ALICE}"))])
            .await;
        assert_eq!(res.status(), StatusCode::OK);
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    async fn start_cursor(&self) -> String {
        let body = self.get_json("/v1/changes/start-cursor").await;
        body["cursor"].as_str().unwrap().to_owned()
    }

    /// Commits `event` and wakes the bus, as a commit does.
    async fn commit(&self, event: NewEvent) {
        let mut tx = self.world.uow.begin().await.unwrap();
        let seq = tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
        self.bus.publish(seq).await.unwrap();
    }

    async fn rename(&self, node: &Node, to: &str) {
        let event = NewEvent::new(
            self.world.tenant(),
            EventKind::FileRenamed,
            Some(SubjectId::new("alice")),
        )
        .node(node)
        .change("name", "old", to);
        self.commit(event).await;
    }

    async fn trash(&self, node: &Node) {
        let actor = Some(SubjectId::new("alice"));
        let event = NewEvent::new(self.world.tenant(), EventKind::FileTrashed, actor).node(node);
        self.commit(event).await;
    }
}

fn new_name(message: &Message) -> String {
    message.change()["fields"]["name"]["new"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn a_stream_has_the_sse_headers_and_pushes_each_change() {
    let api = api();
    let (drive, root) = api.world.personal_drive("alice").await;
    api.rename(&root, "before").await;
    let res = api
        .send(
            "/v1/changes/watch",
            &[("authorization", &format!("Bearer {READER}"))],
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let header = |name: &str| res.headers()[name].to_str().unwrap().to_owned();
    assert!(header("content-type").starts_with("text/event-stream"));
    assert_eq!(header("cache-control"), "no-store");
    assert_eq!(header("x-accel-buffering"), "no");
    let mut reader = Reader::new(res);
    assert_eq!(reader.soon().await.retry.as_deref(), Some("2000"));
    reader.quiet().await;

    api.rename(&root, "after").await;
    let message = reader.change().await;
    let change = message.change();
    assert_eq!(new_name(&message), "after", "only changes after the start");
    assert_eq!(change["kind"], "file.renamed");
    assert_eq!(change["fileId"], root.id.to_string());
    assert_eq!(change["driveId"], drive.id.to_string());
    assert!(message.id.is_some());
}

/// Every message `id` is a feed cursor: `GET /v1/changes` resumes right after its change.
#[tokio::test]
async fn every_message_id_resumes_the_change_feed_at_the_same_place() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let mut reader = api.watch("", ALICE, None).await;
    for name in ["one", "two", "three"] {
        api.rename(&root, name).await;
    }
    let first = reader.change().await;
    assert_eq!(new_name(&first), "one");

    let id = first.id.unwrap();
    let page = api.get_json(&format!("/v1/changes?cursor={id}")).await;
    let names: Vec<&str> = page["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["fields"]["name"]["new"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["two", "three"]);
}

#[tokio::test]
async fn last_event_id_and_cursor_resume_with_exactly_the_missed_changes() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let start = api.start_cursor().await;
    let mut first = api.watch("", ALICE, None).await;
    api.rename(&root, "seen").await;
    let seen = first.change().await.id.unwrap();
    drop(first);

    for n in 0..3 {
        api.rename(&root, &format!("missed {n}")).await;
    }
    // `Last-Event-ID` wins over an older `cursor`.
    let query = format!("cursor={start}");
    let mut by_header = api.watch(&query, ALICE, Some(&seen)).await;
    let mut by_query = api.watch(&format!("cursor={seen}"), ALICE, None).await;
    for reader in [&mut by_header, &mut by_query] {
        for n in 0..3 {
            assert_eq!(new_name(&reader.change().await), format!("missed {n}"));
        }
        reader.quiet().await;
    }
    api.rename(&root, "live").await;
    assert_eq!(new_name(&by_header.change().await), "live");
}

#[tokio::test]
async fn the_kinds_filter_sends_only_those_kinds() {
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let mut reader = api
        .watch("kinds=file.created,file.trashed", ALICE, None)
        .await;
    api.rename(&root, "skipped").await;
    api.trash(&root).await;
    assert_eq!(reader.change().await.change()["kind"], "file.trashed");
}

#[tokio::test]
async fn unknown_and_hidden_kinds_are_400() {
    let api = api();
    for kinds in ["file.exploded", "authz.denied", "file.created,", ""] {
        let (status, problem, _) = api.refused(&format!("kinds={kinds}"), ALICE).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kinds}: {problem}");
        assert_eq!(problem["code"], "invalid_request");
    }
}

#[tokio::test]
async fn an_expired_cursor_is_410_before_the_stream_opens() {
    let api = api();
    let cursor = api.start_cursor().await;
    let retention = api.world.services.settings.event_retention;
    api.world.clock.advance(retention + Duration::from_secs(1));
    for header in [None, Some(cursor.as_str())] {
        let query = header.map_or_else(|| format!("cursor={cursor}"), |_| String::new());
        let bearer = format!("Bearer {ALICE}");
        let mut headers = vec![("authorization", bearer.as_str())];
        if let Some(id) = header {
            headers.push(("last-event-id", id));
        }
        let res = api
            .send(&format!("/v1/changes/watch?{query}"), &headers)
            .await;
        assert_eq!(res.status(), StatusCode::GONE);
        assert!(
            res.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/problem+json")
        );
    }
}

#[tokio::test]
async fn a_tampered_cursor_is_400_and_an_unreadable_drive_404() {
    let api = api();
    let (status, problem, _) = api.refused("cursor=12", ALICE).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{problem}");
    let (bobs, _) = api.world.personal_drive("bob").await;
    let (status, problem, _) = api.refused(&format!("driveId={}", bobs.id), ALICE).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{problem}");
}

#[tokio::test]
async fn a_change_the_caller_cannot_read_is_never_sent() {
    let api = api();
    let (_, alices) = api.world.personal_drive("alice").await;
    let (_, bobs) = api.world.personal_drive("bob").await;
    let mut reader = api.watch("", BOB, None).await;
    api.rename(&alices, "private").await;
    let event = NewEvent::new(
        api.world.tenant(),
        EventKind::FileRenamed,
        Some(SubjectId::new("bob")),
    )
    .node(&bobs)
    .change("name", "old", "mine");
    api.commit(event).await;
    assert_eq!(new_name(&reader.change().await), "mine");
    reader.quiet().await;
}

#[tokio::test]
async fn the_eleventh_stream_is_429_with_retry_after() {
    let api = api();
    let mut open = Vec::new();
    for _ in 0..10 {
        open.push(api.watch("", ALICE, None).await);
    }
    let (status, problem, res) = api.refused("", ALICE).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(problem["code"], "rate_limited");
    assert_eq!(res.headers()["retry-after"], "5");

    open.pop();
    // The closed stream gives its place back once its body is dropped.
    api.watch("", ALICE, None).await;
}

#[tokio::test]
async fn without_the_watch_layer_the_route_is_503_and_without_a_token_401() {
    let world = FakeWorld::new();
    let app = router(&world);
    let req = |token: Option<&str>| {
        let mut req = Request::get("/v1/changes/watch");
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        req.body(Body::empty()).unwrap()
    };
    let res = app.clone().oneshot(req(Some(ALICE))).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    let res = api().app.oneshot(req(None)).await.unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert!(
        res.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("application/problem+json")
    );
}

/// An idle stream gets a `:` comment per keep-alive period and stays open. The 20 s default
/// over a paused minute is `usecases::changes::watch`'s test; here the period is shortened.
#[tokio::test]
async fn an_idle_stream_gets_keepalive_comments_and_stays_open() {
    let api = api_with(WatchSettings {
        keepalive: Duration::from_millis(200),
        ..WatchSettings::default()
    });
    api.world.personal_drive("alice").await;
    let mut reader = api.watch("", ALICE, None).await;
    let started = tokio::time::Instant::now();
    let mut keepalives = 0;
    while started.elapsed() < Duration::from_millis(900) {
        let message = reader.soon().await;
        assert!(message.comment, "{message:?}");
        assert_eq!(message.data, None);
        keepalives += 1;
    }
    assert!(keepalives >= 2, "{keepalives} keep-alives");
}

/// Changes outside `kinds` move the resume point: an `id`-only message replaces a keep-alive,
/// and resuming from it skips them.
#[tokio::test]
async fn a_checkpoint_id_resumes_past_changes_the_stream_does_not_show() {
    let api = api_with(WatchSettings {
        keepalive: Duration::from_millis(200),
        ..WatchSettings::default()
    });
    let (_, root) = api.world.personal_drive("alice").await;
    let mut reader = api.watch("kinds=file.trashed", ALICE, None).await;
    api.rename(&root, "skipped").await;
    let checkpoint = loop {
        let message = reader.soon().await;
        if !message.comment {
            break message;
        }
    };
    assert_eq!(checkpoint.data, None, "{checkpoint:?}");
    let id = checkpoint.id.expect("a cursor");
    let page = api.get_json(&format!("/v1/changes?cursor={id}")).await;
    assert_eq!(
        page["changes"],
        serde_json::json!([]),
        "the rename is behind it"
    );

    api.trash(&root).await;
    let mut resumed = api.watch("kinds=file.trashed", ALICE, Some(&id)).await;
    assert_eq!(resumed.change().await.change()["kind"], "file.trashed");
}

#[tokio::test]
async fn shutdown_ends_every_stream() {
    let api = api_with(WatchSettings {
        keepalive: Duration::from_secs(300),
        ..WatchSettings::default()
    });
    let mut reader = api.watch("", ALICE, None).await;
    api.hub.shutdown();
    let end = tokio::time::timeout(Duration::from_secs(2), reader.next()).await;
    assert_eq!(end.expect("ended at once"), None);
    let (status, _, _) = api.refused("", ALICE).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

/// Retention R6 and AI pipeline AI16: holds, policy changes, refusals and what is sent to a
/// model are pushed to nobody, and cannot be asked for.
#[tokio::test]
async fn retention_decisions_and_ai_events_are_never_pushed() {
    let kinds = [
        EventKind::LegalHoldPlaced,
        EventKind::LegalHoldChanged,
        EventKind::LegalHoldReleased,
        EventKind::RetentionRefused,
        EventKind::RetentionPolicyChanged,
        EventKind::AiContentSent,
        EventKind::AiConsentChanged,
        EventKind::AiPurged,
    ];
    let api = api();
    let (_, root) = api.world.personal_drive("alice").await;
    let mut reader = api.watch("", ALICE, None).await;
    for kind in kinds {
        let actor = Some(SubjectId::new("alice"));
        let event = NewEvent::new(api.world.tenant(), kind, actor).node(&root);
        api.commit(event.field("name", "Case 7")).await;
        let (status, problem, _) = api.refused(&format!("kinds={kind}"), ALICE).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {problem}");
    }
    api.rename(&root, "after").await;
    let message = reader.change().await;
    assert_eq!(new_name(&message), "after", "the first change pushed");
}
