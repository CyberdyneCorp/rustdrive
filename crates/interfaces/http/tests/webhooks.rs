//! Webhook subscriptions over HTTP (`/v1/webhooks`, tasks 3.2, 3.5 and 3.6; decisions C7, C8
//! and C11 of phase 5), over the in-memory fakes with the scripted egress guard: the secret is
//! shown once, writes need `drive.webhooks.manage`, unreadable filter folders are 404, refused
//! targets 422 `egress_blocked`, someone else's subscription 404, replay re-delivers after a
//! feed cursor, and every change is audited.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::fakes::{FakeAuthenticator, FakeEgress, FakeWorld};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::download::testing::provision_keys;
use rustdrive_application::usecases::webhooks::replay::ReplayJob;
use rustdrive_application::{RequestContext, UnitOfWork};
use rustdrive_domain::{
    AttemptStatus, BlockClass, DeliveryId, DeliveryState, EventKind, EventSeq, NewEvent, NewNode,
    Node, NodeId, NodeKind, NodeName, Permission, SubjectId, WebhookAttempt, WebhookDelivery,
    WebhookId, webhook_id,
};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const ALICE: &str = "alice-token";
const BOB: &str = "bob-token";
const MEMBER: &str = "member-token";
const ADMIN: &str = "admin-token";
const TARGET: &str = "https://hooks.example.com/rd";

struct Api {
    world: FakeWorld,
    egress: Arc<FakeEgress>,
    app: axum::Router,
    /// `Projects` in alice's drive.
    folder: Node,
    /// bob's drive root: alice cannot read it.
    unreadable: Node,
}

/// `subject` as a member holding `drive.webhooks.manage` (an organization grant).
fn manager(world: &FakeWorld, subject: &str) -> RequestContext {
    let mut ctx = world.ctx(subject);
    ctx.permissions.insert(Permission::ManageWebhooks);
    ctx
}

async fn folder(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::Folder,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("alice"),
        at: world.clock.now(),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

fn state(world: &FakeWorld, auth: FakeAuthenticator) -> (ApiState, AppState) {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let app = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    (health, app)
}

async fn api() -> Api {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, manager(&world, "alice"));
    auth.insert(BOB, manager(&world, "bob"));
    auth.insert(MEMBER, world.ctx("carol"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let (_, alices) = world.personal_drive("alice").await;
    let projects = folder(&world, &alices, "Projects").await;
    let (_, bobs) = world.personal_drive("bob").await;
    let egress = Arc::new(FakeEgress::default());
    let (health, state) = state(&world, auth);
    let app = rustdrive_http::egress::layer(router(health, state), egress.clone());
    Api {
        world,
        egress,
        app,
        folder: projects,
        unreadable: bobs,
    }
}

impl Api {
    async fn call(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let (status, _, body) = self.call_full(method, path, bearer, body).await;
        (status, body)
    }

    async fn call_full(
        &self,
        method: Method,
        path: &str,
        bearer: &str,
        body: Option<Value>,
    ) -> (StatusCode, axum::http::HeaderMap, Value) {
        let builder = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {bearer}"));
        let req = match body {
            Some(json) => builder
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => builder.body(Body::empty()),
        };
        let res = self.app.clone().oneshot(req.unwrap()).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            headers,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn create(&self, bearer: &str, body: Value) -> (StatusCode, Value) {
        self.call(Method::POST, "/v1/webhooks", bearer, Some(body))
            .await
    }

    /// Creates a subscription as alice and returns its ID.
    async fn subscribe(&self, filter: Value) -> String {
        let body = json!({"targetUrl": TARGET, "filter": filter});
        let (status, body) = self.create(ALICE, body).await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }

    async fn count(&self) -> usize {
        self.world.uow.state().await.webhooks.subscriptions.len()
    }

    async fn audited(&self, kind: EventKind) -> Vec<rustdrive_domain::Event> {
        let events = self.world.uow.events_of(kind).await;
        assert!(events.iter().all(|e| e.audited), "{kind} is audited");
        events
    }
}

fn webhook_uuid(id: &str) -> WebhookId {
    WebhookId::from_uuid(id.parse().unwrap())
}

#[tokio::test]
async fn the_secret_is_shown_once_and_never_again() {
    let api = api().await;
    let body = json!({
        "targetUrl": TARGET,
        "filter": {"folderIds": [api.folder.id.to_string()], "kinds": ["file.created"]},
    });
    let (status, headers, created) = api
        .call_full(Method::POST, "/v1/webhooks", ALICE, Some(body))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(headers["cache-control"], "no-store");
    let secret = created["secret"].as_str().unwrap();
    assert!(secret.starts_with("whsec_"), "{secret}");
    assert_eq!(created["owner"], "alice");
    assert_eq!(created["status"], "active");
    assert_eq!(created["filter"]["kinds"], json!(["file.created"]));
    assert_eq!(created["filter"]["folderIds"][0], api.folder.id.to_string());
    let id = created["id"].as_str().unwrap();

    let (status, got) = api
        .call(Method::GET, &format!("/v1/webhooks/{id}"), ALICE, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{got}");
    assert_eq!(got.get("secret"), None);
    let (_, list) = api.call(Method::GET, "/v1/webhooks", ALICE, None).await;
    assert_eq!(list["webhooks"][0]["id"], id);
    let text = format!("{got}{list}");
    assert!(!text.contains(secret) && !text.contains("whsec_"), "{text}");
}

#[tokio::test]
async fn creating_needs_the_manage_permission() {
    let api = api().await;
    let (status, body) = api.create(MEMBER, json!({"targetUrl": TARGET})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["code"], "forbidden");
    assert_eq!(api.count().await, 0);
    let (status, body) = api.create(ADMIN, json!({"targetUrl": TARGET})).await;
    assert_eq!(status, StatusCode::CREATED, "admins hold it: {body}");
}

#[tokio::test]
async fn an_unreadable_filter_folder_is_not_found() {
    let api = api().await;
    let body = json!({
        "targetUrl": TARGET,
        "filter": {"folderIds": [api.unreadable.id.to_string()]},
    });
    let (status, body) = api.create(ALICE, body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["code"], "not_found");
    assert_eq!(api.count().await, 0);
}

#[tokio::test]
async fn unknown_or_hidden_kinds_are_invalid() {
    let api = api().await;
    for kind in ["no.such.kind", "webhook.created", "file.starred"] {
        let body = json!({"targetUrl": TARGET, "filter": {"kinds": [kind]}});
        let (status, body) = api.create(ALICE, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{kind}: {body}");
    }
    assert_eq!(api.count().await, 0);
}

/// The SSRF rows of the subscription API (task 3.7's suite runs every `ssrf_*` test): private
/// and metadata targets are refused at creation and on a retarget, naming only the class.
#[tokio::test]
async fn ssrf_webhook_targets() {
    let api = api().await;
    // As the egress guard classifies them after resolution.
    api.egress
        .block_host("169.254.169.254", BlockClass::PrivateAddress);
    api.egress
        .block_host("rebind.example.com", BlockClass::PrivateAddress);
    for target in [
        "http://10.0.0.5/hook",
        "https://169.254.169.254/",
        "https://rebind.example.com/in",
    ] {
        let (status, body) = api.create(ALICE, json!({"targetUrl": target})).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{target}: {body}");
        assert_eq!(body["code"], "egress_blocked", "{target}");
        let detail = body["detail"].as_str().unwrap();
        assert!(
            !detail.contains("10.0.0.5") && !detail.contains("169.254"),
            "{detail}"
        );
    }
    assert_eq!(api.count().await, 0);

    let id = api.subscribe(json!({})).await;
    let path = format!("/v1/webhooks/{id}");
    let retarget = json!({"targetUrl": "https://169.254.169.254/latest/meta-data"});
    let (status, body) = api.call(Method::PATCH, &path, ALICE, Some(retarget)).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert_eq!(body["code"], "egress_blocked");
    let (_, got) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(got["targetUrl"], TARGET, "nothing changed");
    assert!(api.egress.requests().is_empty(), "a check never sends");
}

#[tokio::test]
async fn without_an_egress_guard_a_target_is_never_accepted() {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, manager(&world, "alice"));
    let (health, state) = state(&world, auth);
    let app = router(health, state);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/v1/webhooks")
        .header("authorization", format!("Bearer {ALICE}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"targetUrl": TARGET}).to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(world.uow.state().await.webhooks.subscriptions.is_empty());
}

#[tokio::test]
async fn someone_elses_subscription_is_not_found() {
    let api = api().await;
    let id = api.subscribe(json!({})).await;
    let path = format!("/v1/webhooks/{id}");
    let calls = [
        (Method::GET, path.clone(), None),
        (Method::PATCH, path.clone(), Some(json!({"active": false}))),
        (Method::DELETE, path.clone(), None),
        (Method::GET, format!("{path}/deliveries"), None),
        (Method::POST, format!("{path}/replay?from=anything"), None),
    ];
    for (method, uri, body) in calls {
        let (status, answer) = api.call(method.clone(), &uri, BOB, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
        assert_eq!(answer["code"], "not_found");
    }
    let (_, list) = api.call(Method::GET, "/v1/webhooks", BOB, None).await;
    assert_eq!(list["webhooks"], json!([]));
    let (status, _) = api.call(Method::GET, &path, ADMIN, None).await;
    assert_eq!(status, StatusCode::OK, "a tenant admin sees it");
}

#[tokio::test]
async fn an_admin_cannot_retarget_or_refilter_someone_elses_subscription() {
    let api = api().await;
    let id = api
        .subscribe(json!({"folderIds": [api.folder.id.to_string()]}))
        .await;
    let path = format!("/v1/webhooks/{id}");
    let (_, before) = api.call(Method::GET, &path, ALICE, None).await;
    let patches = [
        json!({"targetUrl": "https://attacker.example.net/steal"}),
        json!({"filter": {}}),
        json!({"targetUrl": "https://attacker.example.net/steal", "active": false}),
    ];
    for patch in patches {
        let (status, body) = api.call(Method::PATCH, &path, ADMIN, Some(patch)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(body["code"], "not_found");
    }
    let (_, after) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(after, before, "nothing changed");
    let updated = api.audited(EventKind::WebhookUpdated).await;
    assert_eq!(updated.len(), 0, "no webhook.updated");

    let disable = Some(json!({"active": false}));
    let (status, body) = api.call(Method::PATCH, &path, ADMIN, disable).await;
    assert_eq!(status, StatusCode::OK, "an admin may disable: {body}");
    assert_eq!(body["status"], "disabled");
}

#[tokio::test]
async fn every_change_is_audited_with_the_actor_and_the_subscription() {
    let api = api().await;
    let id = api.subscribe(json!({})).await;
    let path = format!("/v1/webhooks/{id}");
    let retarget = json!({"targetUrl": "https://hooks.example.com/v2"});
    let (status, body) = api.call(Method::PATCH, &path, ALICE, Some(retarget)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["targetUrl"], "https://hooks.example.com/v2");
    let (status, body) = api
        .call(Method::PATCH, &path, ALICE, Some(json!({"active": false})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "disabled");
    assert_eq!(body["disabledReason"], "owner");
    let (status, body) = api
        .call(Method::PATCH, &path, ALICE, Some(json!({"active": true})))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "active");
    assert_eq!(body.get("disabledReason"), None);
    let cursor = start_cursor(&api).await;
    let replay = format!("{path}/replay?from={cursor}");
    let (status, body) = api.call(Method::POST, &replay, ALICE, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, _) = api.call(Method::DELETE, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = api.call(Method::GET, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let kinds = [
        (EventKind::WebhookCreated, 1),
        (EventKind::WebhookUpdated, 2),
        (EventKind::WebhookDisabled, 1),
        (EventKind::WebhookReplayed, 1),
        (EventKind::WebhookDeleted, 1),
    ];
    for (kind, expected) in kinds {
        let events = api.audited(kind).await;
        assert_eq!(events.len(), expected, "{kind}");
        for event in events {
            assert_eq!(event.actor, Some(SubjectId::new("alice")), "{kind}");
            assert_eq!(event.payload["subscription_id"], id.as_str(), "{kind}");
        }
    }
}

async fn start_cursor(api: &Api) -> String {
    let (status, body) = api
        .call(Method::GET, "/v1/changes/start-cursor", ALICE, None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body["cursor"].as_str().unwrap().to_owned()
}

async fn append(api: &Api, node: &Node) -> EventSeq {
    let event = NewEvent::new(api.world.tenant(), EventKind::FileCreated, None).node(node);
    let mut tx = api.world.uow.begin().await.unwrap();
    tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
    EventSeq(api.world.uow.state().await.events.last_seq)
}

async fn run_replay_jobs(api: &Api) {
    let s = &api.world.services;
    let handler = ReplayJob::new(s.uow.clone(), s.ids.clone(), s.clock.clone());
    let jobs: Vec<_> = api
        .world
        .uow
        .state()
        .await
        .jobs
        .jobs
        .into_values()
        .collect();
    for job in jobs.iter().filter(|j| j.kind == ReplayJob::KIND) {
        handler.run(job).await.unwrap();
    }
}

#[tokio::test]
async fn a_replay_redelivers_every_matching_event_after_the_cursor() {
    let api = api().await;
    let filter = json!({"folderIds": [api.folder.id.to_string()]});
    let id = api.subscribe(filter).await;
    append(&api, &api.folder).await;
    let cursor = start_cursor(&api).await;
    let after = append(&api, &api.folder).await;
    let outside = folder(&api.world, &api.unreadable, "Elsewhere").await;
    append(&api, &outside).await;

    let path = format!("/v1/webhooks/{id}/replay?from={cursor}");
    let (status, body) = api.call(Method::POST, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let (status, body) = api.call(Method::POST, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "one replay at a time: {body}");
    run_replay_jobs(&api).await;
    let state = api.world.uow.state().await;
    let replayed: Vec<EventSeq> = state
        .webhook_deliveries
        .deliveries
        .values()
        .filter(|d| d.subscription == webhook_uuid(&id) && d.generation == 1)
        .map(|d| d.event_seq)
        .collect();
    assert_eq!(replayed, [after]);
}

#[tokio::test]
async fn a_bad_or_expired_cursor_is_refused_before_anything_is_queued() {
    let api = api().await;
    let id = api.subscribe(json!({})).await;
    let cursor = start_cursor(&api).await;
    let path = format!("/v1/webhooks/{id}/replay?from=not-a-cursor");
    let (status, body) = api.call(Method::POST, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let retention = api.world.services.settings.event_retention;
    api.world.clock.advance(retention + Duration::from_secs(1));
    let path = format!("/v1/webhooks/{id}/replay?from={cursor}");
    let (status, body) = api.call(Method::POST, &path, ALICE, None).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    assert_eq!(body["code"], "cursor_expired");
    let replayed = api.world.uow.events_of(EventKind::WebhookReplayed).await;
    assert_eq!(replayed.len(), 0, "nothing is queued");
}

async fn seed_delivery(api: &Api, id: &str, seq: i64, attempts: &[(u32, bool)]) -> DeliveryId {
    let subscription = webhook_uuid(id);
    let world = &api.world;
    let delivery = WebhookDelivery {
        id: DeliveryId::from_uuid(Uuid::now_v7()),
        tenant: world.tenant(),
        subscription,
        event_seq: EventSeq(seq),
        event_kind: EventKind::FileCreated,
        node: Some(api.folder.id),
        generation: 0,
        webhook_id: webhook_id(subscription, EventSeq(seq)),
        state: DeliveryState::Pending,
        attempts: 0,
        next_attempt_at: Some(world.clock.now()),
        created_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.webhook_deliveries().insert_new(&delivery).await.unwrap();
    for (number, ok) in attempts {
        world.clock.advance(Duration::from_secs(30));
        let attempt = WebhookAttempt {
            tenant: world.tenant(),
            delivery: delivery.id,
            number: *number,
            at: world.clock.now(),
            status: if *ok {
                AttemptStatus::Succeeded
            } else {
                AttemptStatus::Failed
            },
            response_code: Some(if *ok { 200 } else { 503 }),
            error_class: (!ok).then(|| "http_status".to_owned()),
        };
        tx.webhook_deliveries()
            .record_attempt(&attempt)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    delivery.id
}

#[tokio::test]
async fn the_delivery_log_lists_attempts_newest_first_in_pages() {
    let api = api().await;
    let id = api.subscribe(json!({})).await;
    seed_delivery(&api, &id, 5, &[(1, false), (2, false), (3, true)]).await;
    // Queued, not attempted yet (as after a replay, the newest rows): no line, and they take
    // no room on a page.
    for seq in 6..9 {
        seed_delivery(&api, &id, seq, &[]).await;
    }
    let mut seen = Vec::new();
    let mut page_sizes = Vec::new();
    let mut path = format!("/v1/webhooks/{id}/deliveries?pageSize=2");
    loop {
        let (status, body) = api.call(Method::GET, &path, ALICE, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        page_sizes.push(body["deliveries"].as_array().unwrap().len());
        for line in body["deliveries"].as_array().unwrap() {
            assert_eq!(line["kind"], "file.created");
            assert_eq!(line["fileId"], api.folder.id.to_string());
            let expected = webhook_id(webhook_uuid(&id), EventSeq(5));
            assert_eq!(
                line["webhookId"],
                expected.as_str(),
                "one ID for every attempt"
            );
            seen.push((
                line["attempt"].as_u64().unwrap(),
                line["status"].as_str().unwrap().to_owned(),
                line["responseCode"].as_u64().unwrap(),
            ));
        }
        match body["nextPageToken"].as_str() {
            Some(token) => {
                path = format!("/v1/webhooks/{id}/deliveries?pageSize=2&pageToken={token}");
            }
            None => break,
        }
    }
    assert_eq!(
        seen,
        [
            (3, "succeeded".to_owned(), 200),
            (2, "failed".to_owned(), 503),
            (1, "failed".to_owned(), 503),
        ]
    );
    assert_eq!(page_sizes, [2, 1], "full pages, no empty page");
    let (_, body) = api
        .call(
            Method::GET,
            &format!("/v1/webhooks/{id}/deliveries"),
            ALICE,
            None,
        )
        .await;
    assert_eq!(body["deliveries"][1]["error"], "http_status");
}

/// Each log entry carries a cursor just before its event, so the owner can replay from an
/// entry; past retention the entry has none.
#[tokio::test]
async fn a_log_entry_carries_a_cursor_that_replays_its_event() {
    let api = api().await;
    let filter = json!({"folderIds": [api.folder.id.to_string()]});
    let id = api.subscribe(filter).await;
    let event = append(&api, &api.folder).await;
    seed_delivery(&api, &id, event.0, &[(1, false)]).await;

    let deliveries = format!("/v1/webhooks/{id}/deliveries");
    let (status, body) = api.call(Method::GET, &deliveries, ALICE, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let cursor = body["deliveries"][0]["cursor"].as_str().unwrap().to_owned();
    let replay = format!("/v1/webhooks/{id}/replay?from={cursor}");
    let (status, body) = api.call(Method::POST, &replay, ALICE, None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    run_replay_jobs(&api).await;
    let replayed: Vec<EventSeq> = api
        .world
        .uow
        .state()
        .await
        .webhook_deliveries
        .deliveries
        .values()
        .filter(|d| d.subscription == webhook_uuid(&id) && d.generation == 1)
        .map(|d| d.event_seq)
        .collect();
    assert_eq!(
        replayed,
        [event],
        "the entry's own event is delivered again"
    );

    let retention = api.world.services.settings.event_retention;
    api.world.clock.advance(retention + Duration::from_secs(1));
    let (_, body) = api.call(Method::GET, &deliveries, ALICE, None).await;
    assert!(
        body["deliveries"][0].get("cursor").is_none(),
        "no cursor past retention: {body}"
    );
}
