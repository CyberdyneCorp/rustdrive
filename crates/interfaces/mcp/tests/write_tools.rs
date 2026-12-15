//! The write and share tools (task 2.5) through rmcp's client on the in-process router over the
//! fakes (decision C14).
//!
//! Each tool is compared with the same call through the REST router: two worlds are built the
//! same way (the fakes' IDs and clock are deterministic), one takes the REST request and the
//! other the tool call, and both must end with exactly the same events. Events carry the
//! `audited` flag the audit writer turns into chain entries (decision A3), so equal events mean
//! equal audit rows. Then the refusals: a ReBAC-denied `move` and an undetermined graph change
//! nothing, `set_metadata` leaves the namespaces of hooks, protocols and the system alone, and
//! sharing needs `rustdrive:share`.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request};
use http_body_util::BodyExt;
use rmcp::RoleClient;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::service::RunningService;
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rustdrive_application::fakes::{FakeAuthenticator, FakeWorld, TestAuthz};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::page::PageCursor;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::metadata::{Change, WriteMetadata, write_metadata};
use rustdrive_application::usecases::tree::{CreateFolder, create_folder};
use rustdrive_application::usecases::upload::testing::{provision_keys, upload_bytes};
use rustdrive_application::{AppError, RequestContext};
use rustdrive_domain::{
    Access, Event, EventKind, HookName, MetadataWriter, Namespace, Node, NodeId, Protocol, Scope,
    SubjectId, TenantId, Timestamp,
};
use rustdrive_http::{ApiState, AppState};
use rustdrive_mcp::{McpSettings, McpState, PageTokenSigner};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use tower::ServiceExt as _;

const AGENT: &str = "alice";
const WRITE: &[Scope] = &[Scope::Read, Scope::Write];
const SHARE: &[Scope] = &[Scope::Read, Scope::Share];
const READ: &[Scope] = &[Scope::Read];

// --- fixture ------------------------------------------------------------------------------

/// What every test starts from, built the same way in each world so the IDs match.
#[derive(Debug, Clone, PartialEq)]
struct Fixture {
    /// Alice's personal root.
    root: Node,
    /// `notes.txt` in Alice's root.
    notes: Node,
    /// The folder `archive` in Alice's root.
    archive: Node,
    /// `bob.txt` in Bob's drive, which Alice may only read.
    bobs: Node,
}

async fn fixture(world: &FakeWorld) -> Fixture {
    provision_keys(world).await;
    for user in ["alice", "bob", "eve"] {
        world.join(user).await;
    }
    let alice = world.ctx("alice");
    let (_, root) = world.personal_drive("alice").await;
    let notes = upload_bytes(world, &alice, root.id, "notes.txt", b"hello agent")
        .await
        .node;
    let folder = CreateFolder {
        parent: root.id,
        name: "archive".into(),
    };
    let archive = create_folder(&world.services, &alice, folder)
        .await
        .unwrap();
    let (bob_drive, bob_root) = world.personal_drive("bob").await;
    let bobs = upload_bytes(world, &world.ctx("bob"), bob_root.id, "bob.txt", b"bob")
        .await
        .node;
    world.authz.grant_drive("alice", bob_drive.id, Access::Read);
    Fixture {
        root,
        notes,
        archive,
        bobs,
    }
}

async fn events(world: &FakeWorld) -> Vec<Event> {
    world.uow.state().await.events.events
}

async fn node(world: &FakeWorld, id: NodeId) -> Node {
    world.uow.state().await.tree.nodes[&id].clone()
}

// --- REST side ----------------------------------------------------------------------------

/// The REST router over its own world, with Alice's read-and-write token.
struct Rest {
    world: FakeWorld,
    app: axum::Router,
}

const REST_TOKEN: &str = "alice-rest";

impl Rest {
    fn start(world: FakeWorld) -> Self {
        let auth = FakeAuthenticator::default();
        auth.insert(REST_TOKEN, world.ctx(AGENT));
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        let app = rustdrive_http::router(health, state);
        Self { world, app }
    }

    /// Sends `body` (JSON unless `content_type` says otherwise); the status and JSON answer.
    async fn send(&self, method: Method, path: &str, body: Body, content_type: &str) -> Value {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {REST_TOKEN}"))
            .header("content-type", content_type)
            .body(body)
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert!(status.is_success(), "{status}: {body}");
        body
    }

    async fn json(&self, method: Method, path: &str, body: &Value) -> Value {
        let body = Body::from(body.to_string());
        self.send(method, path, body, "application/json").await
    }
}

// --- MCP side -----------------------------------------------------------------------------

/// Page tokens are not used by the write tools.
#[derive(Debug)]
struct NoPageTokens;

impl PageTokenSigner for NoPageTokens {
    fn sign(
        &self,
        _: TenantId,
        _: &str,
        _: &[(&str, &str)],
        _: &PageCursor,
        _: Timestamp,
    ) -> Result<String, AppError> {
        unreachable!("the write tools hand out no cursor")
    }

    fn verify(
        &self,
        _: TenantId,
        _: &str,
        _: &[(&str, &str)],
        _: &str,
        _: Timestamp,
    ) -> Result<PageCursor, AppError> {
        unreachable!("the write tools take no cursor")
    }
}

/// The `/mcp` router over its own world, served on a loopback port.
struct Mcp {
    world: FakeWorld,
    base: String,
    auth: Arc<FakeAuthenticator>,
}

impl Mcp {
    async fn start(world: FakeWorld) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let auth = Arc::new(FakeAuthenticator::default());
        let state = McpState {
            auth: auth.clone(),
            router: Arc::new(TenantRouter::single(world.services.clone())),
            page_tokens: Arc::new(NoPageTokens),
            settings: Arc::new(McpSettings {
                resource_url: format!("{base}/mcp"),
                issuer: "https://id.example".into(),
                read_chunk_bytes: 262_144,
                read_max_file_bytes: 10 << 20,
            }),
        };
        let app = rustdrive_mcp::router(state);
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { world, base, auth }
    }

    /// An rmcp client acting as `subject`, a member whose token carries exactly `scopes`.
    async fn client(&self, subject: &str, scopes: &[Scope]) -> Client {
        let names: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
        let token = format!("{subject}:{}", names.join(","));
        let ctx = RequestContext {
            scopes: scopes.iter().copied().collect(),
            ..self.world.ctx(subject)
        };
        self.auth.insert(&token, ctx);
        let uri = format!("{}/mcp", self.base);
        let config = StreamableHttpClientTransportConfig::with_uri(uri).auth_header(token);
        let transport = StreamableHttpClientTransport::from_config(config);
        Client(().serve(transport).await.unwrap())
    }
}

struct Client(RunningService<RoleClient, ()>);

impl Client {
    async fn call(&self, name: &'static str, arguments: Value) -> CallToolResult {
        let Value::Object(arguments) = arguments else {
            panic!("arguments must be an object")
        };
        let params = CallToolRequestParams::new(name).with_arguments(arguments);
        self.0.call_tool(params).await.unwrap()
    }

    /// Calls `name`, which must succeed; its structured result.
    async fn ok(&self, name: &'static str, arguments: Value) -> Value {
        let result = self.call(name, arguments).await;
        assert_eq!(result.is_error, Some(false), "{result:?}");
        result.structured_content.expect("a structured result")
    }

    /// Calls `name`, which must fail with a tool error; the error's code.
    async fn error_code(&self, name: &'static str, arguments: Value) -> String {
        let result = self.call(name, arguments).await;
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let body = result.structured_content.unwrap_or_default();
        body["code"].as_str().unwrap_or_default().to_owned()
    }
}

// --- the same call through REST and MCP ----------------------------------------------------

/// A REST world and an MCP world, built identically.
struct Twin {
    rest: Rest,
    mcp: Mcp,
    fx: Fixture,
}

impl Twin {
    async fn start() -> Self {
        let rest_world = FakeWorld::new();
        let mcp_world = FakeWorld::new();
        let fx = fixture(&rest_world).await;
        assert_eq!(fixture(&mcp_world).await, fx, "deterministic fixtures");
        Self {
            rest: Rest::start(rest_world),
            mcp: Mcp::start(mcp_world).await,
            fx,
        }
    }

    /// Both worlds hold the same events, and the last ones are `kinds` by the agent.
    async fn assert_same_events(&self, kinds: &[EventKind]) {
        let rest = events(&self.rest.world).await;
        let mcp = events(&self.mcp.world).await;
        assert_eq!(mcp, rest, "the tool writes exactly what REST writes");
        let tail = &mcp[mcp.len() - kinds.len()..];
        let got: Vec<EventKind> = tail.iter().map(|e| e.kind).collect();
        assert_eq!(got, kinds);
        for event in tail {
            assert_eq!(event.actor.as_ref().map(SubjectId::as_str), Some(AGENT));
        }
    }
}

/// MCP spec, "Upload creates a version and an event".
#[tokio::test]
async fn upload_file_writes_what_a_rest_upload_writes() {
    let t = Twin::start().await;
    let path = format!(
        "/v1/files?uploadType=media&parentId={}&name=agent.txt",
        t.fx.root.id
    );
    let body = Body::from("written by an agent");
    let rest = t.rest.send(Method::POST, &path, body, "text/plain").await;

    let agent = t.mcp.client(AGENT, WRITE).await;
    let args = json!({"parentId": t.fx.root.id.as_uuid(), "name": "agent.txt", "content": "written by an agent"});
    let result = agent.ok("upload_file", args).await;

    assert_eq!(result["file"]["id"], rest["id"]);
    assert_eq!(result["file"]["name"], "agent.txt");
    assert_eq!(result["file"]["mimeType"], "text/plain");
    assert_eq!(result["versionId"], rest["currentVersionId"]);
    t.assert_same_events(&[EventKind::FileCreated]).await;
    let id: uuid::Uuid = serde_json::from_value(rest["id"].clone()).unwrap();
    let created = node(&t.mcp.world, NodeId::from_uuid(id)).await;
    assert_eq!(created.size, "written by an agent".len() as u64);
    let version = created.current_version.map(|v| json!(v.as_uuid()));
    assert_eq!(version, Some(result["versionId"].clone()));
}

#[tokio::test]
async fn move_writes_what_a_rest_patch_writes() {
    let t = Twin::start().await;
    let path = format!("/v1/files/{}", t.fx.notes.id);
    let changes = json!({"parentId": t.fx.archive.id.as_uuid(), "name": "moved.txt"});
    t.rest.json(Method::PATCH, &path, &changes).await;

    let agent = t.mcp.client(AGENT, WRITE).await;
    let args = json!({"nodeId": t.fx.notes.id.as_uuid(), "newParentId": t.fx.archive.id.as_uuid(), "newName": "moved.txt"});
    let result = agent.ok("move", args).await;

    assert_eq!(result["file"]["id"], json!(t.fx.notes.id.as_uuid()));
    assert_eq!(result["file"]["parentId"], json!(t.fx.archive.id.as_uuid()));
    assert_eq!(result["file"]["name"], "moved.txt");
    t.assert_same_events(&[EventKind::FileMoved]).await;
}

#[tokio::test]
async fn set_metadata_writes_what_a_rest_put_writes() {
    let t = Twin::start().await;
    let doc = json!({"status": "signed", "parties": 2});
    let path = format!("/v1/files/{}/metadata/legal.contract", t.fx.notes.id);
    t.rest.json(Method::PUT, &path, &doc).await;

    let agent = t.mcp.client(AGENT, WRITE).await;
    let args =
        json!({"nodeId": t.fx.notes.id.as_uuid(), "namespace": "legal.contract", "document": doc});
    let result = agent.ok("set_metadata", args).await;

    assert_eq!(result["nodeId"], json!(t.fx.notes.id.as_uuid()));
    assert_eq!(result["document"], doc);
    assert_eq!(result["updatedBy"], AGENT);
    t.assert_same_events(&[EventKind::MetadataUpdated]).await;
}

#[tokio::test]
async fn annotate_writes_what_a_rest_annotation_writes() {
    let t = Twin::start().await;
    let anchor = json!({"type": "text_range", "start": 0, "end": 5});
    let body = json!({"text": "check this"});
    let path = format!("/v1/files/{}/annotations", t.fx.notes.id);
    let rest = t
        .rest
        .json(
            Method::POST,
            &path,
            &json!({"anchor": anchor, "body": body}),
        )
        .await;

    let agent = t.mcp.client(AGENT, WRITE).await;
    let args = json!({"fileId": t.fx.notes.id.as_uuid(), "anchor": anchor, "body": body});
    let result = agent.ok("annotate", args).await;

    assert_eq!(result["annotationId"], rest["id"]);
    assert_eq!(result["fileId"], json!(t.fx.notes.id.as_uuid()));
    assert_eq!(result["versionId"], rest["versionId"]);
    t.assert_same_events(&[EventKind::AnnotationCreated]).await;
}

/// A token with `rustdrive:share` but not `rustdrive:write` shares: the sharing tools need
/// only the share scope (decision C4).
#[tokio::test]
async fn share_writes_what_a_rest_grant_writes() {
    let t = Twin::start().await;
    let grant = json!({"subject": {"type": "user", "id": "bob"}, "role": "viewer"});
    let path = format!("/v1/files/{}/permissions", t.fx.notes.id);
    let rest = t.rest.json(Method::POST, &path, &grant).await;

    let agent = t.mcp.client(AGENT, SHARE).await;
    let args = json!({"nodeId": t.fx.notes.id.as_uuid(), "subjectType": "user", "subjectId": "bob", "role": "viewer"});
    let result = agent.ok("share", args).await;

    assert_eq!(result["permissionId"], rest["id"]);
    assert_eq!(result["nodeId"], json!(t.fx.notes.id.as_uuid()));
    assert_eq!(result["role"], "viewer");
    t.assert_same_events(&[EventKind::PermissionAdded]).await;
    assert!(events(&t.mcp.world).await.last().unwrap().audited);
}

#[tokio::test]
async fn create_share_link_writes_what_a_rest_link_writes() {
    let t = Twin::start().await;
    let expires = t.mcp.world.clock.now() + time::Duration::days(7);
    let link =
        json!({"role": "view", "expiresAt": expires.format(&Rfc3339).unwrap(), "maxDownloads": 3});
    let path = format!("/v1/files/{}/links", t.fx.notes.id);
    let rest = t.rest.json(Method::POST, &path, &link).await;

    let agent = t.mcp.client(AGENT, SHARE).await;
    let args = json!({"nodeId": t.fx.notes.id.as_uuid(), "role": "view", "expiresInDays": 7, "maxDownloads": 3});
    let result = agent.ok("create_share_link", args).await;

    assert_eq!(result["linkId"], rest["link"]["id"]);
    assert_eq!(result["nodeId"], json!(t.fx.notes.id.as_uuid()));
    assert_eq!(
        result["expiresAt"],
        json!(expires.format(&Rfc3339).unwrap())
    );
    assert_eq!(result["maxDownloads"], 3);
    assert_eq!(result["passwordProtected"], false);
    let url = result["url"].as_str().unwrap();
    assert!(url.contains("/s/"), "{url}");
    assert_ne!(
        url,
        rest["url"].as_str().unwrap(),
        "every link has its own token"
    );
    t.assert_same_events(&[EventKind::LinkCreated]).await;
}

#[tokio::test]
async fn create_file_request_writes_what_a_rest_request_writes() {
    let t = Twin::start().await;
    let request = json!({"title": "Receipts", "instructions": "PDF only"});
    let path = format!("/v1/folders/{}/requests", t.fx.archive.id);
    let rest = t.rest.json(Method::POST, &path, &request).await;

    let agent = t.mcp.client(AGENT, SHARE).await;
    let args = json!({"folderId": t.fx.archive.id.as_uuid(), "title": "Receipts", "instructions": "PDF only"});
    let result = agent.ok("create_file_request", args).await;

    assert_eq!(result["requestId"], rest["request"]["id"]);
    assert_eq!(result["folderId"], json!(t.fx.archive.id.as_uuid()));
    assert_eq!(result["title"], "Receipts");
    assert!(result["url"].as_str().unwrap().contains("/r/"), "{result}");
    t.assert_same_events(&[EventKind::FileRequestCreated]).await;
}

// --- refusals -----------------------------------------------------------------------------

/// The content events a refused call must not write.
fn writes(events: &[Event]) -> Vec<EventKind> {
    events
        .iter()
        .map(|e| e.kind)
        .filter(|k| !matches!(k, EventKind::AuthzDenied | EventKind::McpToolDenied))
        .collect()
}

/// MCP spec, "Scope allows but ReBAC denies": Alice reads Bob's file but may not write it.
#[tokio::test]
async fn a_rebac_denied_move_changes_nothing() {
    let world = FakeWorld::new();
    let fx = fixture(&world).await;
    let mcp = Mcp::start(world).await;
    let before = events(&mcp.world).await;
    let agent = mcp.client(AGENT, WRITE).await;

    let rename = json!({"nodeId": fx.bobs.id.as_uuid(), "newName": "mine.txt"});
    assert_eq!(agent.error_code("move", rename).await, "forbidden");
    let into_mine = json!({"nodeId": fx.bobs.id.as_uuid(), "newParentId": fx.archive.id.as_uuid()});
    assert_eq!(agent.error_code("move", into_mine).await, "forbidden");

    // Eve reads nothing of Alice's: the file does not exist for her.
    let eve = mcp.client("eve", WRITE).await;
    let steal = json!({"nodeId": fx.notes.id.as_uuid(), "newName": "x.txt"});
    assert_eq!(eve.error_code("move", steal).await, "not_found");

    assert_eq!(node(&mcp.world, fx.bobs.id).await, fx.bobs);
    assert_eq!(node(&mcp.world, fx.notes.id).await, fx.notes);
    let after = events(&mcp.world).await;
    assert_eq!(writes(&after), writes(&before));
}

/// An undetermined authorization answer is retryable, never a denial and never an allow.
#[tokio::test]
async fn an_unavailable_graph_refuses_a_write_as_retryable() {
    let world = FakeWorld::with_authz(TestAuthz::Rebac);
    let fx = fixture(&world).await;
    let mcp = Mcp::start(world).await;
    let before = events(&mcp.world).await;
    let agent = mcp.client(AGENT, WRITE).await;
    mcp.world.graph.set_unavailable(true);

    let rename = json!({"nodeId": fx.notes.id.as_uuid(), "newName": "renamed.txt"});
    assert_eq!(agent.error_code("move", rename).await, "unavailable");

    assert_eq!(node(&mcp.world, fx.notes.id).await, fx.notes);
    assert_eq!(writes(&events(&mcp.world).await), writes(&before));
}

/// MCP spec, "Reserved namespace", for each owner: hooks, S3, WebDAV and the system.
#[tokio::test]
async fn set_metadata_leaves_reserved_namespaces_unchanged() {
    let world = FakeWorld::new();
    let fx = fixture(&world).await;
    let owners = [
        (
            "hook.exif",
            MetadataWriter::Hook(HookName::parse("exif").unwrap()),
        ),
        ("s3.tags", MetadataWriter::Protocol(Protocol::S3)),
        ("dav.props", MetadataWriter::Protocol(Protocol::Dav)),
        ("system.index", MetadataWriter::System),
    ];
    let alice = world.ctx(AGENT);
    for (namespace, writer) in &owners {
        let cmd = WriteMetadata {
            node: fx.notes.id,
            namespace: (*namespace).to_owned(),
            writer: writer.clone(),
            change: Change::Replace(json!({"owner": "theirs"})),
        };
        write_metadata(&world.services, &alice, cmd, |_| Ok(()))
            .await
            .unwrap();
    }
    let mcp = Mcp::start(world).await;
    let before = events(&mcp.world).await;
    let agent = mcp.client(AGENT, WRITE).await;

    for (namespace, _) in &owners {
        let args = json!({"nodeId": fx.notes.id.as_uuid(), "namespace": namespace, "document": {"owner": "agent"}});
        assert_eq!(
            agent.error_code("set_metadata", args).await,
            "forbidden",
            "{namespace}"
        );
        let state = mcp.world.uow.state().await;
        let key = (
            mcp.world.tenant(),
            fx.notes.id,
            Namespace::parse(*namespace).unwrap(),
        );
        let doc = state.metadata.docs[&key].doc.clone().into_value();
        assert_eq!(doc, json!({"owner": "theirs"}), "{namespace}");
    }
    assert_eq!(writes(&events(&mcp.world).await), writes(&before));
}

/// Without `rustdrive:share` no sharing tool runs, even with `rustdrive:write`; without
/// `rustdrive:write` no write tool runs. Nothing is written either way. (Listing and the
/// `mcp.tool_denied` record are the gate's, tested with it.)
#[tokio::test]
async fn each_tool_needs_its_own_scope() {
    let world = FakeWorld::new();
    let fx = fixture(&world).await;
    let mcp = Mcp::start(world).await;
    let before = events(&mcp.world).await;

    let writer = mcp.client(AGENT, WRITE).await;
    let share = json!({"nodeId": fx.notes.id.as_uuid(), "subjectType": "user", "subjectId": "bob", "role": "viewer"});
    let link = json!({"nodeId": fx.notes.id.as_uuid(), "role": "view"});
    let request = json!({"folderId": fx.archive.id.as_uuid(), "title": "Receipts"});
    for (tool, args) in [
        ("share", share),
        ("create_share_link", link),
        ("create_file_request", request),
    ] {
        assert_eq!(
            writer.error_code(tool, args).await,
            "insufficient_scope",
            "{tool}"
        );
    }

    for scopes in [SHARE, READ] {
        let agent = mcp.client(AGENT, scopes).await;
        let upload = json!({"parentId": fx.root.id.as_uuid(), "name": "a.txt", "content": "x"});
        assert_eq!(
            agent.error_code("upload_file", upload).await,
            "insufficient_scope"
        );
        let rename = json!({"nodeId": fx.notes.id.as_uuid(), "newName": "b.txt"});
        assert_eq!(agent.error_code("move", rename).await, "insufficient_scope");
    }

    // The gate records each refusal (`mcp.tool_denied`); nothing else is written.
    assert_eq!(writes(&events(&mcp.world).await), writes(&before));
}

/// As in REST, who may not manage a node learns nothing from a malformed subject.
#[tokio::test]
async fn a_malformed_group_is_reported_to_managers_only() {
    let world = FakeWorld::new();
    let fx = fixture(&world).await;
    let mcp = Mcp::start(world).await;
    let args = json!({"nodeId": fx.notes.id.as_uuid(), "subjectType": "group", "subjectId": "editors", "role": "viewer"});

    let eve = mcp.client("eve", SHARE).await;
    assert_eq!(eve.error_code("share", args.clone()).await, "not_found");
    let alice = mcp.client(AGENT, SHARE).await;
    assert_eq!(alice.error_code("share", args).await, "invalid_subject");
}

#[tokio::test]
async fn a_move_or_link_with_nothing_valid_to_do_is_an_invalid_request() {
    let world = FakeWorld::new();
    let fx = fixture(&world).await;
    let mcp = Mcp::start(world).await;
    let agent = mcp
        .client(AGENT, &[Scope::Read, Scope::Write, Scope::Share])
        .await;

    let nothing = json!({"nodeId": fx.notes.id.as_uuid()});
    assert_eq!(agent.error_code("move", nothing).await, "invalid_request");
    let never = json!({"nodeId": fx.notes.id.as_uuid(), "role": "view", "expiresInDays": 0});
    assert_eq!(
        agent.error_code("create_share_link", never).await,
        "invalid_request"
    );
    let unknown = json!({"nodeId": fx.notes.id.as_uuid(), "role": "owner"});
    assert_eq!(
        agent.error_code("create_share_link", unknown).await,
        "invalid_request"
    );
}

/// Quotas task 4.7: a write past the tenant's limit is refused with REST's figures and
/// creates nothing; reading at the limit still works.
#[tokio::test]
async fn an_upload_past_the_limit_is_refused_with_the_figures_and_reads_still_work() {
    let world = FakeWorld::new();
    let fx = fixture(&world).await;
    let mcp = Mcp::start(world).await;
    let agent = mcp.client(AGENT, WRITE).await;
    let args = json!({"parentId": fx.root.id.as_uuid(), "name": "hi.txt", "content": "hi"});
    let hi = agent.ok("upload_file", args).await["file"]["id"].clone();
    // "hello agent", "bob" and "hi": the tenant is exactly full.
    let (tenant, now) = (mcp.world.tenant(), mcp.world.clock.now());
    let state = mcp.world.uow.shared_state();
    state.lock().await.usage.limit_tenant(tenant, Some(16), now);
    let before = events(&mcp.world).await;

    let args = json!({"parentId": fx.root.id.as_uuid(), "name": "more.txt", "content": "more"});
    let result = agent.call("upload_file", args).await;
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let body = result.structured_content.expect("a structured error");
    assert_eq!(body["code"], "quota_exceeded", "{body}");
    assert_eq!(body["scope"], "tenant", "{body}");
    assert_eq!(body["freeBytes"], 0, "{body}");
    assert_eq!(body["limitBytes"], 16, "{body}");
    assert_eq!(body["usedBytes"], 16, "{body}");
    assert_eq!(body["requiredBytes"], 4, "{body}");
    let detail = body["detail"].as_str().unwrap();
    assert!(
        detail.contains("the organization's storage limit"),
        "{detail}"
    );
    assert!(detail.contains("0 of 16 bytes free"), "{detail}");
    let state = mcp.world.uow.state().await;
    let created = state
        .tree
        .nodes
        .values()
        .any(|n| n.name.as_str() == "more.txt");
    drop(state);
    assert!(!created, "no file created");
    assert_eq!(events(&mcp.world).await, before);

    let read = agent.ok("read_file", json!({"fileId": hi})).await;
    assert_eq!(read["text"], "hi", "{read}");
}
