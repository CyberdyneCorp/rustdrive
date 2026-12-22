//! AI insights over HTTP (change `ai-metadata-pipeline`, tasks 4.1 and 4.2), over the in-memory
//! fakes and the fake gateway: every answer of `/v1/files/{id}/insights` with its headers,
//! `canDescribe` on files, the consent at `/v1/admin/ai`, and nothing of it through a share
//! link or the change feed.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::RequestContext;
use rustdrive_application::fakes::{FakeAuthenticator, FakeModelGateway, FakeWorld, TestAuthz};
use rustdrive_application::jobs::Finished;
use rustdrive_application::ports::model_gateway::GatewayError;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::ai::testing::{self, NOTICE, ai_job, run_ai_jobs};
use rustdrive_application::usecases::ai::{PERSON_RATE, WAIT_FOR_GATEWAY};
use rustdrive_application::usecases::keys::testing::provision_keys;
use rustdrive_application::usecases::keys::{KeyManager, ShredTarget};
use rustdrive_application::usecases::tree::{CreateFolder, create_folder, trash_node};
use rustdrive_application::usecases::upload::set_confidential;
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_domain::{Access, EventKind, Node, NoticeHash, Scope, SubjectId};
use rustdrive_http::{ApiState, AppState, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ALICE: &str = "alice-token";
const MALLORY: &str = "mallory-token";
/// Reads the shared drive, and may not write.
const VIC: &str = "vic-token";
/// Alice, with the read scope only.
const READ_ONLY: &str = "read-only-token";
const ADMIN: &str = "admin-token";
const TEXT: &[u8] = b"Dear Ann, the invoice is due in May.";
/// What the fake model says of a file.
const SUMMARY: &str = "A MARKED SUMMARY";

/// Alice's drive with the feature on.
struct Api {
    world: FakeWorld,
    auth: Arc<FakeAuthenticator>,
    gateway: Arc<FakeModelGateway>,
    root: Node,
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

impl Reply {
    fn header(&self, name: &str) -> &str {
        self.headers.get(name).map_or("", |v| v.to_str().unwrap())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    fn assert_problem(&self, status: u16, code: &str) {
        assert_eq!(self.status.as_u16(), status, "{}", self.text);
        assert_eq!(self.json()["code"], code, "{}", self.text);
    }

    fn assert_pending(&self, state: &str, retry: &str) {
        assert_eq!(self.status, StatusCode::ACCEPTED, "{}", self.text);
        assert_eq!(self.json(), json!({ "state": state }));
        assert_eq!(self.header("retry-after"), retry);
    }
}

/// An organization that has not consented.
async fn unconsented() -> Api {
    unconsented_in(FakeWorld::new()).await
}

async fn unconsented_in(mut world: FakeWorld) -> Api {
    testing::turn_on(&mut world.services.settings);
    provision_keys(&world).await;
    let auth = FakeAuthenticator::default();
    auth.insert(ALICE, world.ctx("alice"));
    auth.insert(MALLORY, world.ctx("mallory"));
    auth.insert(VIC, world.ctx("vic"));
    auth.insert(ADMIN, world.admin_ctx("root"));
    let mut read_only: RequestContext = world.ctx("alice");
    read_only.scopes = [Scope::Read].into();
    auth.insert(READ_ONLY, read_only);
    let (_, root) = world.personal_drive("alice").await;
    Api {
        world,
        auth: Arc::new(auth),
        gateway: Arc::new(FakeModelGateway::default()),
        root,
    }
}

async fn api() -> Api {
    api_in(FakeWorld::new()).await
}

async fn api_in(world: FakeWorld) -> Api {
    let api = unconsented_in(world).await;
    testing::consent(&api.world.services, &api.world.admin_ctx("root")).await;
    api
}

fn insights(node: &Node) -> String {
    format!("/v1/files/{}/insights", node.id)
}

impl Api {
    /// The router over the services as they are now, so a test may change a setting.
    fn app(&self) -> axum::Router {
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let state = AppState {
            auth: self.auth.clone(),
            router: Arc::new(TenantRouter::single(self.world.services.clone())),
        };
        router(health, state)
    }

    async fn send(&self, request: Request<Body>) -> Reply {
        Self::send_to(self.app(), request).await
    }

    async fn send_to(app: axum::Router, request: Request<Body>) -> Reply {
        let response = app.oneshot(request).await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&body).into_owned();
        Reply {
            status,
            headers,
            text,
        }
    }

    async fn call(&self, method: Method, path: &str, bearer: &str, body: Option<Value>) -> Reply {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {bearer}"));
        let request = match body {
            Some(json) => request
                .header("content-type", "application/json")
                .body(Body::from(json.to_string())),
            None => request.body(Body::empty()),
        };
        self.send(request.unwrap()).await
    }

    async fn get(&self, path: &str, bearer: &str) -> Reply {
        self.call(Method::GET, path, bearer, None).await
    }

    /// A request about `node`'s insights: whatever it answers, nobody may store it.
    async fn about(&self, method: Method, node: &Node, bearer: &str) -> Reply {
        let reply = self.call(method, &insights(node), bearer, None).await;
        assert_eq!(reply.header("cache-control"), "private, no-store");
        reply
    }

    async fn read(&self, node: &Node) -> Reply {
        self.about(Method::GET, node, ALICE).await
    }

    async fn ask(&self, node: &Node) -> Reply {
        self.about(Method::POST, node, ALICE).await
    }

    async fn delete(&self, node: &Node) -> Reply {
        self.about(Method::DELETE, node, ALICE).await
    }

    /// Asserts that all three methods answer `status` and `code` to `bearer`.
    async fn assert_all(&self, node: &Node, bearer: &str, (status, code): (u16, &str)) {
        for method in [Method::GET, Method::POST, Method::DELETE] {
            let reply = self.about(method, node, bearer).await;
            reply.assert_problem(status, code);
        }
    }

    async fn upload_in(&self, folder: &Node, name: &str, data: &[u8]) -> Node {
        let ctx = self.world.ctx("alice");
        upload_bytes(&self.world, &ctx, folder.id, name, data)
            .await
            .node
    }

    async fn upload(&self, name: &str, data: &[u8]) -> Node {
        self.upload_in(&self.root, name, data).await
    }

    async fn folder(&self, name: &str) -> Node {
        let cmd = CreateFolder {
            parent: self.root.id,
            name: name.into(),
        };
        let ctx = self.world.ctx("alice");
        create_folder(&self.world.services, &ctx, cmd)
            .await
            .unwrap()
    }

    async fn confidential(&self, folder: &Node) {
        let ctx = self.world.ctx("alice");
        set_confidential(&self.world.services, &ctx, folder.id, true)
            .await
            .unwrap();
    }

    /// The model answers the next request with `summary`.
    fn script(&self, summary: &str) {
        let answer = json!({"summary": summary, "labels": [], "language": "en"});
        self.gateway.script(Ok(answer.to_string()));
    }

    async fn run(&self) {
        let job = ai_job(&self.world.services, self.gateway.clone());
        let finished = run_ai_jobs(&self.world.services, &job).await;
        assert_eq!(finished, [Finished::Succeeded]);
    }

    /// Asks for `node`'s insights and makes them.
    async fn make(&self, node: &Node) -> Reply {
        self.script(SUMMARY);
        self.ask(node).await.assert_pending("making", "2");
        self.run().await;
        let made = self.read(node).await;
        assert_eq!(made.status, StatusCode::OK, "{}", made.text);
        made
    }

    /// `canDescribe` of the files in `list`, by name.
    fn flags(list: &Value) -> BTreeMap<String, bool> {
        let files = list.as_array().unwrap().iter();
        files
            .map(|f| {
                let name = f["name"].as_str().unwrap().to_owned();
                (name, f["canDescribe"].as_bool().unwrap())
            })
            .collect()
    }
}

// --- /v1/files/{id}/insights (4.1) -----------------------------------------------------------

#[tokio::test]
async fn insights_are_asked_for_made_and_read() {
    let api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    let none = api.read(&file).await;
    none.assert_problem(404, "no_insights");
    assert_eq!(none.json().get("reason"), None, "nobody asked");

    api.script(SUMMARY);
    api.ask(&file).await.assert_pending("making", "2");
    api.ask(&file).await.assert_pending("making", "2");
    api.read(&file).await.assert_pending("making", "2");
    api.run().await;
    assert_eq!(api.gateway.requests().len(), 1);

    let read = api.read(&file).await;
    assert_eq!(read.status, StatusCode::OK, "{}", read.text);
    assert!(!read.headers.contains_key("etag"));
    let body = read.json();
    let expected = json!({
        "fileId": file.id.to_string(),
        "versionId": file.current_version.unwrap().to_string(),
        "summary": SUMMARY,
        "language": "en",
        "suggestedLabels": [],
        "truncated": false,
        "outdated": false,
        "models": ["fake"],
        "provider": "test-gateway",
        "madeAt": body["madeAt"],
    });
    assert_eq!(body, expected);
    let again = api.ask(&file).await;
    assert_eq!((again.status, again.json()), (StatusCode::OK, body));
    assert_eq!(api.gateway.requests().len(), 1, "sent once");
}

/// The answer is data: markup a file made the model write is a JSON string like any other, in a
/// response no browser renders.
#[tokio::test]
async fn markup_in_an_answer_stays_a_json_string() {
    let api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    let markup = r#"<img src=x onerror="alert(1)">"#;
    api.script(markup);
    api.ask(&file).await;
    api.run().await;
    let read = api.read(&file).await;
    assert_eq!(read.header("content-type"), "application/json");
    assert_eq!(read.json()["summary"], markup);
}

#[tokio::test]
async fn a_file_that_waits_for_the_gateway_says_so_and_no_more() {
    let api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    api.gateway.script(Err(GatewayError::Unreachable));
    api.ask(&file).await;
    api.run().await;
    api.read(&file).await.assert_pending("waiting", "60");
    api.ask(&file).await.assert_pending("waiting", "60");
    let deleted = api.delete(&file).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "not sent any more");
    api.world.clock.advance(WAIT_FOR_GATEWAY);
    api.read(&file).await.assert_problem(404, "no_insights");
}

#[tokio::test]
async fn an_attempt_without_insights_gives_its_reason() {
    let api = api().await;
    let empty = api.upload("empty.txt", b" \n ").await;
    api.ask(&empty).await;
    api.run().await;
    for reply in [api.read(&empty).await, api.ask(&empty).await] {
        reply.assert_problem(404, "no_insights");
        assert_eq!(reply.json()["reason"], "no_text");
        assert!(!reply.headers.contains_key("retry-after"), "for good");
    }

    let file = api.upload("letter.txt", TEXT).await;
    for _ in 0..2 {
        api.gateway.script(Ok("not the schema".into()));
    }
    api.ask(&file).await;
    api.run().await;
    let failed = api.read(&file).await;
    failed.assert_problem(404, "no_insights");
    assert_eq!(failed.json()["reason"], "bad_answer");
    let retry: u64 = failed.header("retry-after").parse().unwrap();
    assert!(retry > 0);
    api.world.clock.advance(Duration::from_secs(retry));
    assert!(!api.read(&file).await.headers.contains_key("retry-after"));
    api.ask(&file).await.assert_pending("making", "2");
}

/// Off by the operator, by the organization, and for a file that does not exist: one answer.
#[tokio::test]
async fn while_it_is_off_every_answer_is_the_same_ai_off() {
    let mut api = unconsented().await;
    let file = api.upload("letter.txt", TEXT).await;
    let mut missing = file.clone();
    missing.id = rustdrive_domain::NodeId::from_uuid(uuid::Uuid::from_u128(77));
    let mut bodies = Vec::new();
    for enabled in [true, false] {
        api.world.services.settings.ai.enabled = enabled;
        for node in [&file, &missing] {
            api.assert_all(node, ALICE, (404, "ai_off")).await;
            bodies.push(api.read(node).await.text);
        }
    }
    bodies.dedup();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert_eq!(api.gateway.requests().len(), 0);
}

#[tokio::test]
async fn refusals_have_their_codes_and_send_nothing() {
    let api = api().await;
    let archive = api.upload("a.zip", b"PK\x03\x04 an archive").await;
    api.ask(&archive)
        .await
        .assert_problem(409, "ai_not_allowed");

    let secret = api.folder("secret").await;
    let hidden = api.upload_in(&secret, "a.txt", TEXT).await;
    api.make(&hidden).await;
    api.confidential(&secret).await;
    api.ask(&hidden).await.assert_problem(409, "ai_not_allowed");
    api.read(&hidden).await.assert_problem(404, "no_insights");
    let sent = api.gateway.requests().len();

    let old = api.upload("old.txt", b"an old text").await;
    let ctx = api.world.ctx("alice");
    trash_node(&api.world.services, &ctx, old.id).await.unwrap();
    api.ask(&old).await.assert_problem(409, "conflict");

    let gone = api.upload("gone.txt", b"a shredded text").await;
    let manager = KeyManager::from_services(&api.world.services);
    let version = gone.current_version.unwrap();
    let (tenant, keys) = (api.world.tenant(), SubjectId::new("keys"));
    manager
        .shred(tenant, &keys, ShredTarget::Blob { version })
        .await
        .unwrap();
    api.assert_all(&gone, ALICE, (410, "content_destroyed"))
        .await;
    assert_eq!(api.gateway.requests().len(), sent);
}

#[tokio::test]
async fn limits_answer_429_with_retry_after() {
    let mut api = api().await;
    api.world.services.settings.ai.daily_files_per_tenant = 1;
    let first = api.upload("a.txt", TEXT).await;
    let second = api.upload("b.txt", b"another text").await;
    api.ask(&first).await.assert_pending("making", "2");
    let full = api.ask(&second).await;
    full.assert_problem(429, "ai_limit");
    let wait: u64 = full.header("retry-after").parse().unwrap();
    assert!((1..=86_400).contains(&wait), "until midnight UTC: {wait}");

    api.world.services.settings.ai.daily_files_per_tenant = 500;
    let mut last = api.ask(&second).await;
    for n in 0..=PERSON_RATE {
        let file = api
            .upload(&format!("{n}.txt"), format!("text {n}").as_bytes())
            .await;
        last = api.ask(&file).await;
    }
    last.assert_problem(429, "rate_limited");
    assert!(last.headers.contains_key("retry-after"));
}

#[tokio::test]
async fn who_may_not_read_gets_an_audited_404_and_who_may_not_write_a_403() {
    let api = api().await;
    let (drive, root) = api.world.shared_drive("Team", "alice").await;
    api.world.authz.grant_drive("vic", drive.id, Access::Read);
    let file = api.upload_in(&root, "letter.txt", TEXT).await;
    api.make(&file).await;
    api.assert_all(&file, MALLORY, (404, "not_found")).await;
    let denials = api.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials.len(), 3);
    assert!(denials.iter().all(|d| d.audited));

    let read = api.about(Method::GET, &file, VIC).await;
    assert_eq!(read.json()["summary"], SUMMARY);
    for method in [Method::POST, Method::DELETE] {
        let refused = api.about(method.clone(), &file, VIC).await;
        refused.assert_problem(403, "forbidden");
        let refused = api.about(method, &file, READ_ONLY).await;
        refused.assert_problem(403, "insufficient_scope");
    }
    assert_eq!(api.read(&file).await.status, StatusCode::OK, "still there");
}

#[tokio::test]
async fn insights_being_made_are_not_deleted_and_ready_ones_are() {
    let api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    api.delete(&file).await.assert_problem(404, "no_insights");
    api.script(SUMMARY);
    api.ask(&file).await;
    api.delete(&file).await.assert_problem(409, "conflict");
    api.run().await;
    assert_eq!(api.read(&file).await.json()["summary"], SUMMARY);
    let deleted = api.delete(&file).await;
    assert_eq!((deleted.status.as_u16(), deleted.text.as_str()), (204, ""));
    api.read(&file).await.assert_problem(404, "no_insights");
    api.delete(&file).await.assert_problem(404, "no_insights");
}

/// `Idempotency-Key` keeps a JSON answer in the database, in plain text, and replays it without
/// asking the handler: insights must be in neither.
#[tokio::test]
async fn an_idempotency_key_stores_and_replays_no_insights() {
    let api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    api.make(&file).await;
    let ask = || async {
        let request = Request::post(insights(&file))
            .header("authorization", format!("Bearer {ALICE}"))
            .header("content-type", "application/json")
            .header("idempotency-key", "k1")
            .body(Body::from("{}"));
        api.send(request.unwrap()).await
    };
    assert_eq!(ask().await.json()["summary"], SUMMARY);
    let off = json!({"enabled": false});
    let withdrawn = api
        .call(Method::PUT, "/v1/admin/ai", ADMIN, Some(off))
        .await;
    assert_eq!(withdrawn.status, StatusCode::OK, "{}", withdrawn.text);
    ask().await.assert_problem(404, "ai_off");
}

// --- canDescribe (4.1) -----------------------------------------------------------------------

#[tokio::test]
async fn files_say_whether_the_caller_may_ask() {
    let api = api().await;
    let secret = api.folder("secret").await;
    let hidden = api.upload_in(&secret, "hidden.txt", TEXT).await;
    api.confidential(&secret).await;
    let letter = api.upload("letter.txt", TEXT).await;
    let archive = api.upload("old.zip", b"PK\x03\x04 an archive").await;
    let expected: BTreeMap<String, bool> =
        [("letter.txt", true), ("old.zip", false), ("secret", false)]
            .map(|(name, flag)| (name.to_owned(), flag))
            .into();
    let list = format!("/v1/files?parentId={}", api.root.id);
    let listed = api.get(&list, ALICE).await.json();
    assert_eq!(Api::flags(&listed["files"]), expected);
    let found = api.get("/v1/files?q=name%20~%20%22t%22", ALICE).await;
    let found = Api::flags(&found.json()["files"]);
    assert!(found["letter.txt"], "{found:?}");
    assert!(!found["hidden.txt"], "{found:?}");

    let one = |node: &Node| format!("/v1/files/{}", node.id);
    for (node, flag) in [(&letter, true), (&archive, false), (&hidden, false)] {
        let file = api.get(&one(node), ALICE).await.json();
        assert_eq!(file["canDescribe"], flag, "{}", node.name);
    }
    let read_only = api.get(&one(&letter), READ_ONLY).await.json();
    assert_eq!(read_only["canDescribe"], false, "a token that cannot ask");

    // Every other answer that is a file.
    let starred = json!({"starred": true});
    let updated = api
        .call(Method::PATCH, &one(&letter), ALICE, Some(starred))
        .await;
    assert_eq!(updated.json()["canDescribe"], true);
    let copy = json!({"parentId": api.root.id.to_string(), "name": "copy.txt"});
    let path = format!("{}/copy", one(&letter));
    let copied = api.call(Method::POST, &path, ALICE, Some(copy)).await;
    assert_eq!(copied.json()["canDescribe"], true, "{}", copied.text);
    let upload = Request::post(format!(
        "/v1/files?uploadType=media&parentId={}&name=new.txt",
        api.root.id
    ))
    .header("authorization", format!("Bearer {ALICE}"))
    .header("content-type", "text/plain")
    .body(Body::from("a new text"));
    let uploaded = api.send(upload.unwrap()).await;
    assert_eq!(uploaded.json()["canDescribe"], true, "{}", uploaded.text);
    for (action, flag) in [("trash", false), ("restore", true)] {
        let path = format!("{}/{action}", one(&letter));
        let moved = api.call(Method::POST, &path, ALICE, None).await;
        assert_eq!(moved.json()["canDescribe"], flag, "{action}");
    }
}

#[tokio::test]
async fn shared_files_say_whether_the_caller_may_ask() {
    // Only the graph knows shares.
    let api = api_in(FakeWorld::with_authz(TestAuthz::Rebac)).await;
    api.world.join("vic").await;
    for (name, role) in [("read.txt", "viewer"), ("write.txt", "editor")] {
        let file = api.upload(name, name.as_bytes()).await;
        let grant = json!({"subject": {"type": "user", "id": "vic"}, "role": role});
        let path = format!("/v1/files/{}/permissions", file.id);
        let shared = api.call(Method::POST, &path, ALICE, Some(grant)).await;
        assert!(shared.status.is_success(), "{}", shared.text);
    }
    let listed = api.get("/v1/shared-with-me", VIC).await.json();
    let files = listed["items"].as_array().unwrap().iter();
    let files = Value::Array(files.map(|i| i["file"].clone()).collect());
    let flags = Api::flags(&files);
    assert_eq!(flags.len(), 2);
    assert!(!flags["read.txt"], "a viewer may not ask");
    assert!(flags["write.txt"], "an editor may");
}

#[tokio::test]
async fn nothing_can_be_described_while_it_is_off() {
    let mut api = unconsented().await;
    let file = api.upload("letter.txt", TEXT).await;
    let path = format!("/v1/files/{}", file.id);
    for enabled in [true, false] {
        api.world.services.settings.ai.enabled = enabled;
        assert_eq!(api.get(&path, ALICE).await.json()["canDescribe"], false);
    }
}

// --- /v1/admin/ai (4.1) ----------------------------------------------------------------------

const ADMIN_AI: &str = "/v1/admin/ai";

impl Api {
    async fn put_ai(&self, body: Value) -> Reply {
        self.call(Method::PUT, ADMIN_AI, ADMIN, Some(body)).await
    }
}

fn consent(notice: &NoticeHash) -> Value {
    json!({
        "enabled": true, "providerId": "test-gateway", "noticeSha256": notice.to_string(),
    })
}

#[tokio::test]
async fn an_admin_reads_the_notice_consents_and_withdraws() {
    let api = unconsented().await;
    let shown = api.get(ADMIN_AI, ADMIN).await;
    assert_eq!(shown.status, StatusCode::OK, "{}", shown.text);
    let shown = shown.json();
    let hash = NoticeHash::of(NOTICE);
    assert_eq!(shown["state"], "none");
    assert_eq!(shown.get("consent"), None);
    let provider = &shown["provider"];
    assert_eq!(provider["id"], "test-gateway");
    assert_eq!(provider["notice"], NOTICE);
    assert_eq!(provider["noticeSha256"], hash.to_string());
    assert!(provider["encryptedTransport"].is_boolean());
    assert_eq!(shown["usage"], json!([]));

    let consented = api.put_ai(consent(&hash)).await;
    assert_eq!(consented.status, StatusCode::OK, "{}", consented.text);
    let consented = consented.json();
    assert_eq!(consented["state"], "in_force");
    assert_eq!(consented["consent"]["givenBy"], "root");
    assert_eq!(consented["consent"]["noticeSha256"], hash.to_string());

    let file = api.upload("letter.txt", TEXT).await;
    api.make(&file).await;
    let used = api.get(ADMIN_AI, ADMIN).await.json();
    let day = &used["usage"][0];
    assert_eq!(day["files"], 1);
    assert_eq!(day["day"].as_str().unwrap().len(), "2026-12-22".len());
    assert!(!used.to_string().contains(SUMMARY));

    let withdrawn = api.put_ai(json!({"enabled": false})).await.json();
    assert_eq!(withdrawn["state"], "withdrawn");
    assert_eq!(withdrawn["consent"]["withdrawnBy"], "root");
    api.read(&file).await.assert_problem(404, "ai_off");
}

#[tokio::test]
async fn a_consent_to_what_was_not_shown_is_refused() {
    let mut api = unconsented().await;
    let shown = NoticeHash::of(NOTICE);
    for (missing, name) in [("providerId", "id"), ("noticeSha256", "notice")] {
        let mut body = consent(&shown);
        body.as_object_mut().unwrap().remove(missing);
        let refused = api.put_ai(body).await;
        refused.assert_problem(400, "invalid_request");
        assert!(refused.text.contains(missing), "{name}: {}", refused.text);
    }
    let mut garbled = consent(&shown);
    garbled["noticeSha256"] = json!("abc");
    let refused = api.put_ai(garbled).await;
    refused.assert_problem(400, "invalid_request");

    // The operator changes the notice while the admin reads the old one.
    let settings = &mut api.world.services.settings.ai;
    settings.notice = "Keeps everything.".into();
    settings.provider.as_mut().unwrap().notice = NoticeHash::of("Keeps everything.");
    api.put_ai(consent(&shown))
        .await
        .assert_problem(409, "conflict");
    let mut other = consent(&NoticeHash::of("Keeps everything."));
    other["providerId"] = json!("another-gateway");
    api.put_ai(other).await.assert_problem(409, "conflict");
    assert_eq!(api.get(ADMIN_AI, ADMIN).await.json()["state"], "none");
}

#[tokio::test]
async fn a_changed_notice_makes_the_consent_lapse() {
    let mut api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    api.make(&file).await;
    let settings = &mut api.world.services.settings.ai;
    settings.provider.as_mut().unwrap().notice = NoticeHash::of("Keeps everything.");
    let status = api.get(ADMIN_AI, ADMIN).await.json();
    assert_eq!(status["state"], "lapsed");
    api.read(&file).await.assert_problem(404, "ai_off");
}

#[tokio::test]
async fn while_the_operator_has_it_off_a_consent_can_only_be_withdrawn() {
    let mut never = unconsented().await;
    never.world.services.settings.ai.enabled = false;
    let hash = NoticeHash::of(NOTICE);
    never
        .get(ADMIN_AI, ADMIN)
        .await
        .assert_problem(404, "ai_off");
    for body in [consent(&hash), json!({"enabled": false})] {
        never.put_ai(body).await.assert_problem(404, "ai_off");
    }

    let mut api = api().await;
    api.world.services.settings.ai.enabled = false;
    api.get(ADMIN_AI, ADMIN).await.assert_problem(404, "ai_off");
    api.put_ai(consent(&hash))
        .await
        .assert_problem(404, "ai_off");
    let withdrawn = api.put_ai(json!({"enabled": false})).await;
    assert_eq!(withdrawn.status, StatusCode::OK, "{}", withdrawn.text);
    assert_eq!(withdrawn.json()["state"], "withdrawn");
    assert_eq!(withdrawn.json().get("provider"), None);
    api.world.services.settings.ai.enabled = true;
    let status = api.get(ADMIN_AI, ADMIN).await.json();
    assert_eq!(status["state"], "withdrawn");
}

// --- other surfaces (4.2) --------------------------------------------------------------------

/// A share link's visitor and the change feed learn nothing: not the insights, not that they
/// exist, not that they could be asked for.
#[tokio::test]
async fn links_and_the_change_feed_show_nothing_of_insights() {
    let api = api().await;
    let file = api.upload("letter.txt", TEXT).await;
    // One router: a cursor is signed with its key.
    let feed = api.app();
    let changes = |path: String| {
        let request = Request::get(path).header("authorization", format!("Bearer {ALICE}"));
        Api::send_to(feed.clone(), request.body(Body::empty()).unwrap())
    };
    let start = changes("/v1/changes/start-cursor".into()).await.json();
    let link = |node: &Node| format!("/v1/files/{}/links", node.id);
    let mut tokens = Vec::new();
    for node in [&api.root, &file] {
        let body = json!({"role": "view"});
        let made = api.call(Method::POST, &link(node), ALICE, Some(body)).await;
        assert_eq!(made.status, StatusCode::CREATED, "{}", made.text);
        tokens.push(made.json()["token"].as_str().unwrap().to_owned());
    }
    let mut seen = Vec::new();
    for made in [false, true] {
        if made {
            api.make(&file).await;
        }
        for token in &tokens {
            let request = Request::get(format!("/v1/s/{token}")).body(Body::empty());
            let opened = api.send(request.unwrap()).await;
            assert_eq!(opened.status, StatusCode::OK, "{}", opened.text);
            assert!(opened.text.contains("letter.txt"), "{}", opened.text);
            seen.push(opened.text);
        }
    }
    assert_eq!(seen[..2], seen[2..], "the same before and after");
    for token in &tokens {
        let request = Request::get(format!("/v1/s/{token}/insights")).body(Body::empty());
        let status = api.send(request.unwrap()).await.status;
        assert_eq!(status, StatusCode::NOT_FOUND, "no such route");
    }
    let cursor = start["cursor"].as_str().unwrap();
    let changes = changes(format!("/v1/changes?cursor={cursor}")).await;
    assert_eq!(changes.status, StatusCode::OK, "{}", changes.text);
    seen.push(changes.text);
    let all = seen.concat().to_lowercase();
    for leak in ["candescribe", "insight", "summary"] {
        assert!(!all.contains(leak), "{leak} in {all}");
    }
}
