//! Task 3.1: the role × endpoint authorization matrix (access-control spec, decisions A15 and
//! B11), through the real `/v1` router over `RebacAuthz`.
//!
//! Every cell builds a fresh world: alice's personal drive holds folder `shared`, in it a file
//! with two versions, a trashed file and a destination folder. Each role holds a grant on
//! `shared` (or none) in the `ReBAC` graph, and every node's `parent` tuple and the drive's
//! organizer are written to the same graph, exactly as the outbox writes them. The use cases'
//! own relationship writes (creates, moves, copies) are delivered to that graph too, so a cell
//! sees what production would. Expected answers:
//!
//! - a caller who cannot read the target gets 404, never 403 (A15);
//! - a caller who reads it but lacks the needed level gets 403;
//! - a caller with the level gets a 2xx.
//!
//! The search table runs `GET /v1/files?q=` as each role over the same world: a reader of
//! `shared` finds what each query matches in it, anyone else finds nothing (200, never 403 or
//! 404, and no count). Each grantee also holds the `share_index` row granting writes, and the
//! stranger a row without any relationship, so their candidates are confirmed by the graph.
//!
//! The graph is the in-memory evaluator (`FakeRebac`). With `RUSTDRIVE_TEST_PYLOROS_URL`,
//! `RUSTDRIVE_TEST_PYLOROS_CLIENT_ID`, `RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET` and
//! `RUSTDRIVE_TEST_MATRIX_USERS` (six account UUIDs) set, the graph tables run again on the
//! Pyloros adapter (`tests/pyloros/authz_matrix.py` creates the accounts and runs it); each
//! cell starts its IDs at a random point and deletes the relationships it wrote.
//!
//! Operations whose stream has not landed yet answer 501 for every role. Only the
//! operations listed in [`PENDING`] may: a 501 from any other operation fails its table, and so
//! does an operation of [`PENDING`] that no longer answers 501, so the list shrinks as each
//! stream lands. A test reads the operation list from the OpenAPI document, so a new endpoint
//! without a row (or a documented exclusion) fails.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt;
use rustdrive_application::authz::{RebacAuthz, relationships};
use rustdrive_application::fakes::{FakeAuthenticator, FakeRebac, FakeWorld, TestAuthz};
use rustdrive_application::outbox::{DeliveryTiming, Relationships};
use rustdrive_application::ports::{
    Decision, LookupPage, RebacError, RebacPort, ResourcePage, ShareEntry,
};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_application::usecases::download::testing::{SeededFile, seed_file};
use rustdrive_application::usecases::keys::testing::provision_keys;
use rustdrive_application::usecases::thumbnails::testing as thumbnails;
use rustdrive_application::{RequestContext, UnitOfWork};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_domain::{
    Access, BulkCheck, Check, Drive, DriveRole, Lookup, NewNode, Node, NodeId, NodeKind, NodeName,
    ObjectRef, Permission, Relationship, RelationshipBatch, RelationshipOp, Role, ScopedSubject,
    ShareRole, Subject, SubjectId,
};
use rustdrive_http::{ApiState, AppState, router};
use secrecy::SecretString;
use serde_json::{Value, json};
use tower::ServiceExt;

// ---------------------------------------------------------------------------------------------
// The graph: the in-memory evaluator or a live Pyloros, behind a recorder for clean-up.

/// Records the relationships written through it, so a cell can delete them afterwards.
#[derive(Debug)]
struct Recorder {
    inner: Arc<dyn RebacPort>,
    live: Mutex<HashSet<Relationship>>,
}

impl Recorder {
    fn new(inner: Arc<dyn RebacPort>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            live: Mutex::new(HashSet::new()),
        })
    }

    async fn seed(&self, tuples: Vec<Relationship>) {
        for chunk in tuples.chunks(100) {
            let ops = chunk.iter().cloned().map(RelationshipOp::Write).collect();
            self.write(&RelationshipBatch::new(ops).unwrap())
                .await
                .unwrap();
        }
    }

    /// Deletes every relationship this cell left in the graph.
    async fn clean_up(&self) {
        let left: Vec<Relationship> = self.live.lock().unwrap().drain().collect();
        for chunk in left.chunks(100) {
            let ops = chunk.iter().cloned().map(RelationshipOp::Delete).collect();
            let batch = RelationshipBatch::new(ops).unwrap();
            self.inner.write(&batch).await.unwrap();
        }
    }
}

#[async_trait]
impl RebacPort for Recorder {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.inner.check(check).await
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.inner.check_bulk(checks).await
    }

    async fn lookup_resources(
        &self,
        lookup: &Lookup,
        page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        self.inner.lookup_resources(lookup, page).await
    }

    async fn write(&self, batch: &RelationshipBatch) -> Result<(), RebacError> {
        self.inner.write(batch).await?;
        let mut live = self.live.lock().unwrap();
        for op in batch.ops() {
            match op {
                RelationshipOp::Write(r) => live.insert(r.clone()),
                RelationshipOp::Delete(r) => live.remove(r),
            };
        }
        Ok(())
    }
}

/// Where the graph tables run.
#[derive(Clone)]
enum Backend {
    /// A fresh in-memory evaluator per cell.
    Fake,
    /// One live Pyloros, shared by every cell.
    Pyloros {
        port: Arc<dyn RebacPort>,
        users: [String; 6],
    },
}

impl Backend {
    fn port(&self) -> Arc<dyn RebacPort> {
        match self {
            Backend::Fake => Arc::new(FakeRebac::default()),
            Backend::Pyloros { port, .. } => port.clone(),
        }
    }

    /// The subject of account `index`: a name for the fake, a Pyloros account UUID otherwise.
    fn user(&self, index: usize, name: &str) -> String {
        match self {
            Backend::Fake => name.to_owned(),
            Backend::Pyloros { users, .. } => users[index].clone(),
        }
    }

    fn is_live(&self) -> bool {
        matches!(self, Backend::Pyloros { .. })
    }
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The live Pyloros, or `None` (with a notice) when its settings are not all set.
fn pyloros() -> Option<Backend> {
    let required = env("RUSTDRIVE_REQUIRE_PYLOROS").is_some();
    let (Some(url), Some(users)) = (
        env("RUSTDRIVE_TEST_PYLOROS_URL"),
        env("RUSTDRIVE_TEST_MATRIX_USERS"),
    ) else {
        assert!(
            !required,
            "RUSTDRIVE_REQUIRE_PYLOROS is set but RUSTDRIVE_TEST_PYLOROS_URL or \
             RUSTDRIVE_TEST_MATRIX_USERS is not"
        );
        eprintln!(
            "skipped on Pyloros: RUSTDRIVE_TEST_PYLOROS_URL or RUSTDRIVE_TEST_MATRIX_USERS is not set"
        );
        return None;
    };
    let secret = env("RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET").expect("the client secret");
    let client = env("RUSTDRIVE_TEST_PYLOROS_CLIENT_ID").expect("the client ID");
    let mut config = PylorosRebacConfig::new(&url, &client, SecretString::from(secret));
    // Cells run in parallel against one shared Pyloros.
    config.request_timeout = Duration::from_secs(30);
    config.write_timeout = Duration::from_secs(30);
    let users: Vec<String> = users.split(',').map(|u| u.trim().to_owned()).collect();
    Some(Backend::Pyloros {
        port: Arc::new(PylorosRebac::new(config).expect("an HTTP client")),
        users: users.try_into().expect("six account UUIDs"),
    })
}

// ---------------------------------------------------------------------------------------------
// Callers.

/// A caller of the node table: a drive role or a grant on the `shared` folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeRole {
    /// Owns the personal drive (`drive#organizer`).
    DriveOwner,
    Owner,
    Editor,
    Commenter,
    Viewer,
    /// No relationship at all.
    Stranger,
}

impl NodeRole {
    const ALL: [NodeRole; 6] = [
        NodeRole::DriveOwner,
        NodeRole::Owner,
        NodeRole::Editor,
        NodeRole::Commenter,
        NodeRole::Viewer,
        NodeRole::Stranger,
    ];

    fn level(self) -> Option<Access> {
        match self {
            NodeRole::DriveOwner | NodeRole::Owner => Some(Access::Manage),
            NodeRole::Editor => Some(Access::Write),
            NodeRole::Commenter => Some(Access::Comment),
            NodeRole::Viewer => Some(Access::Read),
            NodeRole::Stranger => None,
        }
    }

    fn grant(self) -> Option<ShareRole> {
        match self {
            NodeRole::Owner => Some(ShareRole::Owner),
            NodeRole::Editor => Some(ShareRole::Editor),
            NodeRole::Commenter => Some(ShareRole::Commenter),
            NodeRole::Viewer => Some(ShareRole::Viewer),
            NodeRole::DriveOwner | NodeRole::Stranger => None,
        }
    }

    fn account(self) -> (usize, &'static str) {
        match self {
            NodeRole::DriveOwner => (0, "alice"),
            NodeRole::Owner => (1, "olivia"),
            NodeRole::Editor => (2, "ed"),
            NodeRole::Commenter => (3, "cora"),
            NodeRole::Viewer => (4, "vic"),
            NodeRole::Stranger => (5, "mallory"),
        }
    }
}

/// A caller of the drive table, on a shared drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriveCaller {
    Organizer,
    /// `drive#member` plus `editor` on the root folder.
    Member,
    /// `viewer` on a folder of the drive only: no access to the drive itself.
    FolderViewer,
    Stranger,
}

impl DriveCaller {
    const ALL: [DriveCaller; 4] = [
        DriveCaller::Organizer,
        DriveCaller::Member,
        DriveCaller::FolderViewer,
        DriveCaller::Stranger,
    ];

    fn level(self) -> Option<Access> {
        match self {
            DriveCaller::Organizer => Some(Access::Manage),
            DriveCaller::Member => Some(Access::Write),
            DriveCaller::FolderViewer | DriveCaller::Stranger => None,
        }
    }

    fn account(self) -> (usize, &'static str) {
        match self {
            DriveCaller::Organizer => (0, "olga"),
            DriveCaller::Member => (1, "bob"),
            DriveCaller::FolderViewer => (4, "vic"),
            DriveCaller::Stranger => (5, "mallory"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Requests and answers.

#[derive(Debug, Clone)]
struct Call {
    method: Method,
    path: String,
    body: Option<Value>,
    /// Raw bytes instead of a JSON body.
    bytes: Option<Vec<u8>>,
    headers: Vec<(&'static str, String)>,
}

impl Call {
    fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            body: None,
            bytes: None,
            headers: Vec::new(),
        }
    }

    fn get(path: impl Into<String>) -> Self {
        Self::new(Method::GET, path)
    }

    fn json(mut self, body: Value) -> Self {
        self.body = Some(body);
        self
    }

    fn bytes(mut self, bytes: &[u8]) -> Self {
        self.bytes = Some(bytes.to_vec());
        self
    }

    fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

#[derive(Debug)]
struct Reply {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

async fn send(app: &axum::Router, token: &str, call: &Call) -> Reply {
    let mut builder = Request::builder()
        .method(call.method.clone())
        .uri(&call.path)
        .header("authorization", format!("Bearer {token}"));
    for (name, value) in &call.headers {
        builder = builder.header(*name, value);
    }
    let req = match (&call.body, &call.bytes) {
        (Some(body), _) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        (None, Some(bytes)) => builder.body(Body::from(bytes.clone())),
        (None, None) => builder.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

fn app_for(world: &FakeWorld, auth: FakeAuthenticator) -> axum::Router {
    let health = ApiState {
        probes: Vec::new(),
        draining: Arc::new(AtomicBool::new(false)),
        probe_timeout: Duration::from_secs(1),
    };
    let state = AppState {
        auth: Arc::new(auth),
        router: Arc::new(TenantRouter::single(world.services.clone())),
    };
    router(health, state)
}

fn member_ctx(world: &FakeWorld, subject: &str) -> RequestContext {
    world.ctx(subject)
}

/// A world whose `AuthzPort` is `RebacAuthz` over `graph`, and whose use cases deliver their
/// relationship writes to it. IDs start at a random point on a live graph.
fn world_over(backend: &Backend, graph: &Arc<Recorder>) -> FakeWorld {
    let mut world = FakeWorld::with_authz(TestAuthz::Phase1);
    if backend.is_live() {
        let start = u64::from_le_bytes(uuid::Uuid::new_v4().as_bytes()[..8].try_into().unwrap());
        world.ids.continue_after(start >> 1);
    }
    let port: Arc<dyn RebacPort> = graph.clone();
    world.services.authz = Arc::new(RebacAuthz::new(
        port.clone(),
        world.uow.clone(),
        world.authz.clone(),
    ));
    world.services.relationships =
        Relationships::new(port, world.uow.clone(), DeliveryTiming::default());
    world
}

/// Inserts a folder named `name` in `parent`, without events.
async fn seed_folder(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(rustdrive_application::ports::IdGen::next(&*world.ids)),
        kind: NodeKind::Folder,
        name: NodeName::parse(name).unwrap(),
        created_by: SubjectId::new("seed"),
        at: rustdrive_application::ports::Clock::now(&*world.clock),
    };
    let node = Node::child_of(parent, new, world.services.settings.max_depth).unwrap();
    let mut tx = world.uow.begin().await.unwrap();
    tx.tree().insert(&node).await.unwrap();
    tx.commit().await.unwrap();
    node
}

fn parents(nodes: &[&Node]) -> Vec<Relationship> {
    nodes
        .iter()
        .map(|n| relationships::parent(n).unwrap())
        .collect()
}

fn user(world: &FakeWorld, subject: &str) -> ScopedSubject {
    ScopedSubject::caller(world.tenant(), SubjectId::new(subject))
}

// ---------------------------------------------------------------------------------------------
// The node table.

/// One cell's world for the node table.
struct NodeFixture {
    world: FakeWorld,
    graph: Arc<Recorder>,
    app: axum::Router,
    /// The caller's subject.
    caller: String,
    drive_owner: String,
    /// The subject holding the `owner` grant.
    owner: String,
    stranger: String,
    shared: Node,
    dest: Node,
    file: SeededFile,
    /// A picture, with thumbnails on: an allowed request queues its thumbnail (202).
    photo: Node,
    trashed: Node,
}

const TOKEN: &str = "caller";
const ORGANIZER_TOKEN: &str = "organizer";

impl NodeFixture {
    async fn new(backend: &Backend, role: NodeRole) -> Self {
        let graph = Recorder::new(backend.port());
        let mut world = world_over(backend, &graph);
        thumbnails::turn_on(&mut world);
        ai::turn_on(&mut world.services.settings);
        ai::consent(&world.services, &world.admin_ctx("root")).await;
        let subject = |r: NodeRole| {
            let (index, name) = r.account();
            backend.user(index, name)
        };
        // Every account signs in once, so grants and transfers can name it (D-2.1).
        for r in NodeRole::ALL {
            world.join(&subject(r)).await;
        }
        let drive_owner = subject(NodeRole::DriveOwner);
        let (drive, root) = world.personal_drive(&drive_owner).await;
        let shared = seed_folder(&world, &root, "shared").await;
        let dest = seed_folder(&world, &shared, "dest").await;
        let file = seed_file(&world, &shared, "plan.txt", &[b"v1", b"v2"], 64).await;
        let trashed = seed_file(&world, &shared, "old.txt", &[b"old"], 64)
            .await
            .node;
        let photo = thumbnails::seed_photo(&world, &shared, "photo.png")
            .await
            .node;

        let mut tuples = relationships::ownership(&drive).unwrap();
        tuples.extend(parents(&[
            &root, &shared, &dest, &file.node, &photo, &trashed,
        ]));
        for r in NodeRole::ALL {
            if let Some(grant) = r.grant() {
                let to = user(&world, &subject(r));
                tuples.push(Relationship::grant(ObjectRef::node(&shared), grant, &to).unwrap());
            }
        }
        graph.seed(tuples).await;

        let caller = subject(role);
        let auth = FakeAuthenticator::default();
        auth.insert(TOKEN, member_ctx(&world, &caller));
        auth.insert(ORGANIZER_TOKEN, member_ctx(&world, &drive_owner));
        let app = app_for(&world, auth);
        let organizer = world.ctx(&drive_owner);
        rustdrive_application::usecases::tree::trash_node(&world.services, &organizer, trashed.id)
            .await
            .unwrap();
        Self {
            world,
            graph,
            app,
            caller,
            owner: subject(NodeRole::Owner),
            stranger: subject(NodeRole::Stranger),
            drive_owner,
            shared,
            dest,
            file,
            photo,
            trashed,
        }
    }

    fn file_path(&self, rest: &str) -> String {
        format!("/v1/files/{}{rest}", self.file.node.id)
    }

    fn first_version(&self) -> String {
        self.file.versions[0].id.to_string()
    }

    /// Runs `setup` as the drive owner; `None` when the setup route answers 501 (only allowed
    /// for operations in `PENDING`).
    async fn prepare(&self, setup: Option<Setup>) -> Option<Option<String>> {
        let Some(setup) = setup else {
            return Some(None);
        };
        let reply = send(&self.app, ORGANIZER_TOKEN, &setup.call(self)).await;
        if reply.status == StatusCode::NOT_IMPLEMENTED {
            return None;
        }
        assert!(
            reply.status.is_success(),
            "setup {setup:?}: {} {}",
            reply.status,
            reply.body
        );
        Some(Some(setup.id_of(&reply)))
    }
}

/// What a row needs created first, as the drive owner.
#[derive(Debug, Clone, Copy)]
enum Setup {
    /// A direct `viewer` grant on the file to the `owner`-grant holder (no change of anyone's
    /// level), for the permission rows.
    Permission,
    Link,
    FileRequest,
    UploadSession,
    /// A `legal.contract` document on the file.
    Metadata,
    /// A catalog label (its id).
    Label,
    /// An annotation on the file by the drive owner.
    Annotation,
    /// A comment thread on the file by the drive owner.
    Comment,
    /// The file's insights, asked for by the drive owner: a queued job.
    Insights,
}

impl Setup {
    fn call(self, f: &NodeFixture) -> Call {
        match self {
            Setup::Permission => Call::new(Method::POST, f.file_path("/permissions"))
                .json(json!({"subject": {"type": "user", "id": f.owner}, "role": "viewer"})),
            Setup::Link => {
                Call::new(Method::POST, f.file_path("/links")).json(json!({"role": "view"}))
            }
            Setup::FileRequest => Call::new(
                Method::POST,
                format!("/v1/folders/{}/requests", f.shared.id),
            )
            .json(json!({"title": "Receipts"})),
            Setup::UploadSession => tus_create(f.shared.id),
            Setup::Metadata => {
                Call::new(Method::PUT, f.file_path(METADATA)).json(json!({"status": "draft"}))
            }
            Setup::Label => Call::new(Method::POST, "/v1/labels")
                .json(json!({"name": "finance", "color": "#2e7d32"})),
            Setup::Annotation => Call::new(Method::POST, f.file_path("/annotations"))
                .json(json!({"anchor": {"type": "text_range", "start": 0, "end": 2}, "body": {}})),
            Setup::Comment => {
                Call::new(Method::POST, f.file_path("/comments")).json(json!({"body": "hello"}))
            }
            Setup::Insights => Call::new(Method::POST, f.file_path("/insights")),
        }
    }

    fn id_of(self, reply: &Reply) -> String {
        match self {
            Setup::Permission => reply.body["id"].as_str().unwrap().to_owned(),
            Setup::Link => reply.body["link"]["id"].as_str().unwrap().to_owned(),
            Setup::FileRequest => reply.body["request"]["id"].as_str().unwrap().to_owned(),
            Setup::UploadSession => reply.headers["location"].to_str().unwrap().to_owned(),
            Setup::Metadata => METADATA.to_owned(),
            Setup::Insights => String::new(),
            Setup::Label | Setup::Annotation | Setup::Comment => {
                reply.body["id"].as_str().unwrap().to_owned()
            }
        }
    }
}

/// The metadata document the phase-3 rows address, relative to the file.
const METADATA: &str = "/metadata/legal.contract";

fn tus_create(parent: NodeId) -> Call {
    let metadata = format!(
        "parentId {},name {}",
        STANDARD.encode(parent.to_string()),
        STANDARD.encode("upload.bin")
    );
    Call::new(Method::POST, "/v1/uploads")
        .header("tus-resumable", "1.0.0")
        .header("upload-length", "3")
        .header("upload-metadata", metadata)
}

/// How a row judges an allowed caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Allowed {
    /// A 2xx.
    Success,
    /// A 2xx or one of these statuses: the row's own rules may refuse a caller who passed the
    /// authorization check (a transfer to the caller themselves, an unknown job), which is not
    /// what this matrix checks. Never 403, and never 404 where the target exists.
    Or(&'static [u16]),
}

struct NodeRow {
    op: &'static str,
    needed: Access,
    setup: Option<Setup>,
    allowed: Allowed,
    build: fn(&NodeFixture, Option<&str>) -> Call,
}

const fn row(
    op: &'static str,
    needed: Access,
    build: fn(&NodeFixture, Option<&str>) -> Call,
) -> NodeRow {
    NodeRow {
        op,
        needed,
        setup: None,
        allowed: Allowed::Success,
        build,
    }
}

const fn with_setup(mut r: NodeRow, setup: Setup) -> NodeRow {
    r.setup = Some(setup);
    r
}

const fn or(mut r: NodeRow, statuses: &'static [u16]) -> NodeRow {
    r.allowed = Allowed::Or(statuses);
    r
}

/// The node rows: every operation addressed by a file, folder, version, permission, link or
/// file request, with the level the access-control spec requires.
fn node_rows() -> Vec<NodeRow> {
    use Access::{Manage, Read, Write};
    vec![
        row("getFile", Read, |f, _| Call::get(f.file_path(""))),
        row("listFiles", Read, |f, _| {
            Call::get(format!("/v1/files?parentId={}", f.shared.id))
        }),
        row("downloadFile", Read, |f, _| {
            Call::get(f.file_path("/content"))
        }),
        row("getFileThumbnail", Read, |f, _| {
            Call::get(format!("/v1/files/{}/thumbnail", f.photo.id))
        }),
        // Asked for by the owner, they are being made: 202 to a reader, 409 to a deletion.
        with_setup(
            row("getFileInsights", Read, |f, _| {
                Call::get(f.file_path("/insights"))
            }),
            Setup::Insights,
        ),
        row("requestFileInsights", Write, |f, _| {
            Call::new(Method::POST, f.file_path("/insights"))
        }),
        or(
            with_setup(
                row("deleteFileInsights", Write, |f, _| {
                    Call::new(Method::DELETE, f.file_path("/insights"))
                }),
                Setup::Insights,
            ),
            &[409],
        ),
        row("listVersions", Read, |f, _| {
            Call::get(f.file_path("/versions"))
        }),
        row("getVersion", Read, |f, _| {
            Call::get(f.file_path(&format!("/versions/{}", f.first_version())))
        }),
        row("updateFile", Read, |f, _| {
            Call::new(Method::PATCH, f.file_path("")).json(json!({"starred": true}))
        }),
        row("updateFile", Write, |f, _| {
            Call::new(Method::PATCH, f.file_path("")).json(json!({"name": "renamed.txt"}))
        }),
        row("updateFile", Write, |f, _| {
            Call::new(Method::PATCH, f.file_path(""))
                .json(json!({"parentId": f.dest.id.to_string()}))
        }),
        row("updateFile", Manage, |f, _| {
            Call::new(Method::PATCH, format!("/v1/files/{}", f.dest.id))
                .json(json!({"confidential": true}))
        }),
        row("copyFile", Write, |f, _| {
            Call::new(Method::POST, f.file_path("/copy"))
                .json(json!({"parentId": f.dest.id.to_string()}))
        }),
        row("trashFile", Write, |f, _| {
            Call::new(Method::POST, f.file_path("/trash"))
        }),
        row("restoreFile", Write, |f, _| {
            Call::new(Method::POST, format!("/v1/files/{}/restore", f.trashed.id))
        }),
        row("deleteFile", Manage, |f, _| {
            Call::new(Method::DELETE, format!("/v1/files/{}", f.trashed.id))
        }),
        row("createFile", Write, |f, _| {
            Call::new(Method::POST, "/v1/files")
                .json(json!({"kind": "folder", "parentId": f.shared.id.to_string(), "name": "new"}))
        }),
        row("createUpload", Write, |f, _| tus_create(f.shared.id)),
        row("updateVersion", Write, |f, _| {
            Call::new(
                Method::PATCH,
                f.file_path(&format!("/versions/{}", f.first_version())),
            )
            .json(json!({"label": "draft"}))
        }),
        row("restoreVersion", Write, |f, _| {
            let path = format!("/versions/{}/restore", f.first_version());
            Call::new(Method::POST, f.file_path(&path))
        }),
        row("deleteVersion", Manage, |f, _| {
            let path = format!("/versions/{}", f.first_version());
            Call::new(Method::DELETE, f.file_path(&path))
        }),
    ]
    .into_iter()
    .chain(sharing_rows())
    .chain(metadata_rows())
    .chain(annotation_rows())
    .collect()
}

/// Phase 3: metadata documents and labels on files (W2-METADATA, W2-LABELS).
fn metadata_rows() -> Vec<NodeRow> {
    use Access::{Read, Write};
    vec![
        with_setup(
            row("getMetadata", Read, |f, id| {
                Call::get(f.file_path(id.unwrap()))
            }),
            Setup::Metadata,
        ),
        row("putMetadata", Write, |f, _| {
            Call::new(Method::PUT, f.file_path(METADATA)).json(json!({"status": "signed"}))
        }),
        with_setup(
            row("patchMetadata", Write, |f, id| {
                Call::new(Method::PATCH, f.file_path(id.unwrap()))
                    .header("content-type", "application/merge-patch+json")
                    .bytes(br#"{"status": "signed"}"#)
            }),
            Setup::Metadata,
        ),
        with_setup(
            row("deleteMetadata", Write, |f, id| {
                Call::new(Method::DELETE, f.file_path(id.unwrap()))
            }),
            Setup::Metadata,
        ),
        with_setup(
            row("attachLabel", Write, |f, id| {
                Call::new(
                    Method::PUT,
                    f.file_path(&format!("/labels/{}", id.unwrap())),
                )
            }),
            Setup::Label,
        ),
        with_setup(
            row("detachLabel", Write, |f, id| {
                Call::new(
                    Method::DELETE,
                    f.file_path(&format!("/labels/{}", id.unwrap())),
                )
            }),
            Setup::Label,
        ),
    ]
}

/// Phase 3: annotations and comments (W2-ANNOTATIONS, W2-COMMENTS). The drive owner wrote the
/// setup's annotation or comment, so deleting it as someone else needs `manage`.
fn annotation_rows() -> Vec<NodeRow> {
    use Access::{Comment, Manage, Read};
    vec![
        row("listAnnotations", Read, |f, _| {
            Call::get(f.file_path("/annotations"))
        }),
        row("createAnnotation", Comment, |f, _| {
            Call::new(Method::POST, f.file_path("/annotations")).json(
                json!({"anchor": {"type": "time_range", "start_ms": 0, "end_ms": 9}, "body": {}}),
            )
        }),
        with_setup(
            row("getAnnotation", Read, |f, id| {
                Call::get(f.file_path(&format!("/annotations/{}", id.unwrap())))
            }),
            Setup::Annotation,
        ),
        with_setup(
            row("updateAnnotation", Comment, |f, id| {
                let path = format!("/annotations/{}", id.unwrap());
                Call::new(Method::PATCH, f.file_path(&path)).json(json!({"resolved": true}))
            }),
            Setup::Annotation,
        ),
        with_setup(
            row("deleteAnnotation", Manage, |f, id| {
                Call::new(
                    Method::DELETE,
                    f.file_path(&format!("/annotations/{}", id.unwrap())),
                )
            }),
            Setup::Annotation,
        ),
        row("listComments", Read, |f, _| {
            Call::get(f.file_path("/comments"))
        }),
        row("createComment", Comment, |f, _| {
            Call::new(Method::POST, f.file_path("/comments")).json(json!({"body": "hi"}))
        }),
        with_setup(
            row("getComment", Read, |f, id| {
                Call::get(f.file_path(&format!("/comments/{}", id.unwrap())))
            }),
            Setup::Comment,
        ),
        with_setup(
            row("updateComment", Comment, |f, id| {
                let path = format!("/comments/{}", id.unwrap());
                Call::new(Method::PATCH, f.file_path(&path)).json(json!({"resolved": true}))
            }),
            Setup::Comment,
        ),
        with_setup(
            row("deleteComment", Manage, |f, id| {
                Call::new(
                    Method::DELETE,
                    f.file_path(&format!("/comments/{}", id.unwrap())),
                )
            }),
            Setup::Comment,
        ),
    ]
}

/// Phase 2: sharing (W3-SHARING), links (W3-LINKS), file requests (W3-REQUESTS).
fn sharing_rows() -> Vec<NodeRow> {
    use Access::{Manage, Read, Write};
    vec![
        row("listPermissions", Read, |f, _| {
            Call::get(f.file_path("/permissions"))
        }),
        row("createPermission", Manage, |f, _| {
            Call::new(Method::POST, f.file_path("/permissions"))
                .json(json!({"subject": {"type": "user", "id": f.stranger}, "role": "viewer"}))
        }),
        with_setup(
            row("updatePermission", Manage, |f, id| {
                Call::new(
                    Method::PATCH,
                    f.file_path(&format!("/permissions/{}", id.unwrap())),
                )
                .json(json!({"role": "commenter"}))
            }),
            Setup::Permission,
        ),
        with_setup(
            row("deletePermission", Manage, |f, id| {
                Call::new(
                    Method::DELETE,
                    f.file_path(&format!("/permissions/{}", id.unwrap())),
                )
            }),
            Setup::Permission,
        ),
        // The drive owner transferring to themselves: 400.
        or(
            row("transferOwnership", Manage, |f, _| {
                Call::new(Method::POST, f.file_path("/transfer-ownership"))
                    .json(json!({"newOwner": f.drive_owner}))
            }),
            &[400],
        ),
        row("listLinks", Manage, |f, _| Call::get(f.file_path("/links"))),
        row("createLink", Manage, |f, _| {
            Call::new(Method::POST, f.file_path("/links")).json(json!({"role": "view"}))
        }),
        with_setup(
            row("revokeLink", Manage, |_, id| {
                Call::new(Method::DELETE, format!("/v1/links/{}", id.unwrap()))
            }),
            Setup::Link,
        ),
        // Anyone who may create one lists the folder's requests: `manage` sees all of them, a
        // creator only their own (file-requests spec, "Manage file requests").
        row("listFileRequests", Write, |f, _| {
            Call::get(format!("/v1/folders/{}/requests", f.shared.id))
        }),
        row("createFileRequest", Write, |f, _| {
            Call::new(
                Method::POST,
                format!("/v1/folders/{}/requests", f.shared.id),
            )
            .json(json!({"title": "Receipts"}))
        }),
        with_setup(
            row("updateFileRequest", Manage, |_, id| {
                Call::new(Method::PATCH, format!("/v1/requests/{}", id.unwrap()))
                    .json(json!({"title": "Invoices"}))
            }),
            Setup::FileRequest,
        ),
        with_setup(
            row("deleteFileRequest", Manage, |_, id| {
                Call::new(Method::DELETE, format!("/v1/requests/{}", id.unwrap()))
            }),
            Setup::FileRequest,
        ),
    ]
}

/// What the matrix expects of `level` on a row needing `needed` (A15).
fn expectation(level: Option<Access>, needed: Access) -> Expect {
    match level {
        None => Expect::NotFound,
        Some(l) if !l.allows(needed) => Expect::Forbidden,
        Some(_) => Expect::Allowed,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    NotFound,
    Forbidden,
    Allowed,
}

/// Whether `reply` meets `expect`; the message names what went wrong.
fn judge(expect: Expect, allowed: Allowed, reply: &Reply) -> Result<(), String> {
    let s = reply.status;
    let ok = match expect {
        Expect::NotFound => s == StatusCode::NOT_FOUND,
        Expect::Forbidden => s == StatusCode::FORBIDDEN,
        Expect::Allowed => match allowed {
            Allowed::Success => s.is_success(),
            Allowed::Or(statuses) => s.is_success() || statuses.contains(&s.as_u16()),
        },
    };
    if ok {
        return Ok(());
    }
    Err(format!("expected {expect:?}, got {s} {}", reply.body))
}

/// The operations whose route may still answer 501 because their stream has not landed: remove
/// each one when its stream merges (a table fails while a listed operation answers otherwise).
const PENDING: [&str; 0] = [];

/// Results of one table: failures, the operations run and those that answered 501.
#[derive(Default)]
struct Outcome {
    failures: Vec<String>,
    ran: BTreeSet<&'static str>,
    pending: BTreeSet<&'static str>,
}

impl Outcome {
    /// Records that `op` answered `status`; `false` when it was a 501, which ends the cell.
    fn answered(&mut self, op: &'static str, status: StatusCode) -> bool {
        self.ran.insert(op);
        if status == StatusCode::NOT_IMPLEMENTED {
            self.pending.insert(op);
            return false;
        }
        true
    }

    /// Panics on any failure, on a 501 outside [`PENDING`], and on an operation of
    /// [`PENDING`] that no longer answers 501.
    fn finish(mut self, table: &str) {
        for op in &self.pending {
            if !PENDING.contains(op) {
                self.failures
                    .push(format!("{op}: 501, but it is not pending"));
            }
        }
        for op in PENDING {
            if self.ran.contains(op) && !self.pending.contains(op) {
                self.failures
                    .push(format!("{op}: wired now, remove it from PENDING"));
            }
        }
        assert!(
            self.failures.is_empty(),
            "{table}: {} failing cells:\n{}",
            self.failures.len(),
            self.failures.join("\n")
        );
    }
}

async fn node_cell(backend: &Backend, row: &NodeRow, role: NodeRole, out: &mut Outcome) {
    let f = NodeFixture::new(backend, role).await;
    let Some(id) = f.prepare(row.setup).await else {
        out.answered(row.op, StatusCode::NOT_IMPLEMENTED);
        f.graph.clean_up().await;
        return;
    };
    let call = (row.build)(&f, id.as_deref());
    let reply = send(&f.app, TOKEN, &call).await;
    f.graph.clean_up().await;
    if !out.answered(row.op, reply.status) {
        return;
    }
    let expect = expectation(role.level(), row.needed);
    if let Err(why) = judge(expect, row.allowed, &reply) {
        let caller = &f.caller;
        out.failures.push(format!(
            "{} {} as {role:?} ({caller}): {why}",
            call.method, row.op
        ));
    }
}

async fn node_table(backend: &Backend) -> Outcome {
    let mut out = Outcome::default();
    for row in node_rows() {
        for role in NodeRole::ALL {
            node_cell(backend, &row, role, &mut out).await;
        }
    }
    out
}

/// Every role × every node operation, over the in-memory graph.
#[tokio::test]
async fn node_operations_answer_by_the_callers_level() {
    node_table(&Backend::Fake).await.finish("node table");
}

/// The same table over a live Pyloros (skipped without its settings).
#[tokio::test]
async fn node_operations_answer_by_the_callers_level_on_pyloros() {
    let Some(backend) = pyloros() else {
        return;
    };
    node_table(&backend).await.finish("node table on Pyloros");
}

// ---------------------------------------------------------------------------------------------
// The search table (search spec, "Search results respect authorization"; decision C8).

/// A search the caller runs, and the node a reader of `shared` finds with it.
struct SearchRow {
    what: &'static str,
    query: fn(&NodeFixture) -> String,
    found: fn(&NodeFixture) -> &Node,
}

fn search_rows() -> [SearchRow; 3] {
    [
        SearchRow {
            what: "by name",
            query: |_| r#"name ~ "plan""#.to_owned(),
            found: |f| &f.file.node,
        },
        SearchRow {
            what: "in the trash",
            query: |_| r#"trashed AND name ~ "old""#.to_owned(),
            found: |f| &f.trashed,
        },
        SearchRow {
            what: "in a subtree",
            query: |f| format!(r#"under = "{}" AND name ~ "dest""#, f.shared.id),
            found: |f| &f.dest,
        },
    ]
}

/// `/v1/files?q=` with the query percent-encoded.
fn search_path(q: &str) -> String {
    let mut path = String::from("/v1/files?q=");
    for b in q.bytes() {
        if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
            path.push(char::from(b));
        } else {
            write!(path, "%{b:02X}").unwrap();
        }
    }
    path
}

/// The caller's `share_index` row on `shared`, as granting writes it. The stranger gets one
/// too, without any relationship: a grant revoked in the graph before the index caught up,
/// so their search must confirm the candidates and drop them.
async fn index_share(f: &NodeFixture, role: NodeRole) {
    if role == NodeRole::DriveOwner {
        return;
    }
    let entry = ShareEntry {
        tenant: f.world.tenant(),
        subject: Subject::User(SubjectId::new(&f.caller)),
        node: f.shared.id,
        role: role.grant().unwrap_or(ShareRole::Viewer),
        shared_by: SubjectId::new(&f.drive_owner),
        shared_at: rustdrive_application::ports::Clock::now(&*f.world.clock),
    };
    let mut tx = f.world.uow.begin().await.unwrap();
    tx.share_index().upsert(&entry).await.unwrap();
    tx.commit().await.unwrap();
}

/// Every role finds what it reads and nothing else; a search answers 200 for everyone (no
/// 403 or 404: it names no target) and never counts what it hides.
async fn search_table(backend: &Backend) -> Outcome {
    let mut out = Outcome::default();
    for role in NodeRole::ALL {
        let f = NodeFixture::new(backend, role).await;
        index_share(&f, role).await;
        for row in search_rows() {
            let reply = send(&f.app, TOKEN, &Call::get(search_path(&(row.query)(&f)))).await;
            if !out.answered("listFiles", reply.status) {
                continue;
            }
            let expected: Vec<&str> = match role.level() {
                Some(_) => vec![(row.found)(&f).name.as_str()],
                None => Vec::new(),
            };
            if let Err(why) = judge_search(&reply, &expected) {
                out.failures
                    .push(format!("search {} as {role:?}: {why}", row.what));
            }
        }
        f.graph.clean_up().await;
    }
    out
}

fn judge_search(reply: &Reply, expected: &[&str]) -> Result<(), String> {
    if reply.status != StatusCode::OK {
        return Err(format!("expected 200, got {} {}", reply.status, reply.body));
    }
    let names: Vec<&str> = reply.body["files"]
        .as_array()
        .map(|files| files.iter().filter_map(|f| f["name"].as_str()).collect())
        .unwrap_or_default();
    let keys: Vec<&String> = reply
        .body
        .as_object()
        .map_or(Vec::new(), |o| o.keys().collect());
    if names != expected || keys != ["files"] {
        return Err(format!("expected exactly {expected:?}, got {}", reply.body));
    }
    Ok(())
}

/// Every role × the search rows, over the in-memory graph.
#[tokio::test]
async fn search_returns_what_the_caller_reads() {
    search_table(&Backend::Fake).await.finish("search table");
}

/// The same table over a live Pyloros (skipped without its settings).
#[tokio::test]
async fn search_returns_what_the_caller_reads_on_pyloros() {
    let Some(backend) = pyloros() else {
        return;
    };
    search_table(&backend)
        .await
        .finish("search table on Pyloros");
}

// ---------------------------------------------------------------------------------------------
// The drive table.

struct DriveFixture {
    graph: Arc<Recorder>,
    app: axum::Router,
    drive: Drive,
    member: String,
    /// Who `putDriveMember` adds: a real account on Pyloros, which refuses unknown users.
    newcomer: String,
    cursor: String,
}

impl DriveFixture {
    async fn new(backend: &Backend, caller: DriveCaller) -> Self {
        let graph = Recorder::new(backend.port());
        let world = world_over(backend, &graph);
        let subject = |c: DriveCaller| {
            let (index, name) = c.account();
            backend.user(index, name)
        };
        let organizer = subject(DriveCaller::Organizer);
        let member = subject(DriveCaller::Member);
        let (drive, root) = world.shared_drive("Team", &organizer).await;
        world.add_member(drive.id, &member, DriveRole::Member).await;
        let folder = seed_folder(&world, &root, "reports").await;

        let mut tuples =
            relationships::membership(&drive, &SubjectId::new(&organizer), DriveRole::Organizer)
                .unwrap();
        tuples.extend(
            relationships::membership(&drive, &SubjectId::new(&member), DriveRole::Member).unwrap(),
        );
        tuples.extend(parents(&[&root, &folder]));
        let viewer = user(&world, &subject(DriveCaller::FolderViewer));
        tuples.push(
            Relationship::grant(ObjectRef::node(&folder), ShareRole::Viewer, &viewer).unwrap(),
        );
        graph.seed(tuples).await;

        let auth = FakeAuthenticator::default();
        auth.insert(TOKEN, member_ctx(&world, &subject(caller)));
        auth.insert(ORGANIZER_TOKEN, member_ctx(&world, &organizer));
        let app = app_for(&world, auth);
        let start = send(
            &app,
            ORGANIZER_TOKEN,
            &Call::get("/v1/changes/start-cursor"),
        )
        .await;
        let cursor = start.body["cursor"].as_str().unwrap().to_owned();
        Self {
            graph,
            app,
            drive,
            member,
            newcomer: subject(DriveCaller::Stranger),
            cursor,
        }
    }
}

struct DriveRow {
    op: &'static str,
    needed: Access,
    build: fn(&DriveFixture) -> Call,
}

fn drive_rows() -> Vec<DriveRow> {
    use Access::{Manage, Read};
    let r = |op, needed, build| DriveRow { op, needed, build };
    vec![
        r("getDrive", Read, |f: &DriveFixture| {
            Call::get(format!("/v1/drives/{}", f.drive.id))
        }),
        r("updateDrive", Manage, |f: &DriveFixture| {
            Call::new(Method::PATCH, format!("/v1/drives/{}", f.drive.id))
                .json(json!({"name": "Renamed"}))
        }),
        r("listDriveMembers", Read, |f: &DriveFixture| {
            Call::get(format!("/v1/drives/{}/members", f.drive.id))
        }),
        r("putDriveMember", Manage, |f: &DriveFixture| {
            let path = format!("/v1/drives/{}/members/{}", f.drive.id, f.newcomer);
            Call::new(Method::PUT, path).json(json!({"role": "member"}))
        }),
        r("removeDriveMember", Manage, |f: &DriveFixture| {
            let path = format!("/v1/drives/{}/members/{}", f.drive.id, f.member);
            Call::new(Method::DELETE, path)
        }),
        r("listTrash", Read, |f: &DriveFixture| {
            Call::get(format!("/v1/trash?driveId={}", f.drive.id))
        }),
        r("emptyTrash", Manage, |f: &DriveFixture| {
            Call::new(Method::DELETE, format!("/v1/trash?driveId={}", f.drive.id))
        }),
        r("listChanges", Read, |f: &DriveFixture| {
            Call::get(format!(
                "/v1/changes?cursor={}&driveId={}",
                f.cursor, f.drive.id
            ))
        }),
    ]
}

async fn drive_table(backend: &Backend) -> Outcome {
    let mut out = Outcome::default();
    for row in drive_rows() {
        for caller in DriveCaller::ALL {
            let f = DriveFixture::new(backend, caller).await;
            let call = (row.build)(&f);
            let reply = send(&f.app, TOKEN, &call).await;
            f.graph.clean_up().await;
            if !out.answered(row.op, reply.status) {
                continue;
            }
            let expect = expectation(caller.level(), row.needed);
            if let Err(why) = judge(expect, Allowed::Success, &reply) {
                out.failures
                    .push(format!("{} as {caller:?}: {why}", row.op));
            }
        }
    }
    out
}

/// Every drive role × every drive-addressed operation, over the in-memory graph. A grant on a
/// folder of the drive opens no drive-level operation (404).
#[tokio::test]
async fn drive_operations_answer_by_the_callers_drive_role() {
    drive_table(&Backend::Fake).await.finish("drive table");
}

#[tokio::test]
async fn drive_operations_answer_by_the_callers_drive_role_on_pyloros() {
    let Some(backend) = pyloros() else {
        return;
    };
    drive_table(&backend).await.finish("drive table on Pyloros");
}

// ---------------------------------------------------------------------------------------------
// Product permissions, caller-scoped operations and upload sessions (no node level involved).

/// Token roles of the product table (task 3.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenRole {
    Admin,
    Member,
    Guest,
}

impl TokenRole {
    const ALL: [TokenRole; 3] = [TokenRole::Admin, TokenRole::Member, TokenRole::Guest];

    fn ctx(self, world: &FakeWorld) -> RequestContext {
        match self {
            TokenRole::Admin => world.admin_ctx("root"),
            TokenRole::Member => world.ctx("bob"),
            TokenRole::Guest => {
                let mut ctx = world.ctx("gina");
                ctx.roles = [Role::Guest].into();
                ctx.permissions = rustdrive_application::auth::roles::permissions_for(&ctx.roles);
                ctx
            }
        }
    }

    /// The access-control spec's table, written out rather than derived from the server's
    /// role mapping: members and admins create shared drives, guests do not (task 3.5); only
    /// admins hold the `drive.admin.*` permissions.
    fn holds(self, permission: Permission) -> bool {
        match permission {
            Permission::CreateSharedDrive => self != TokenRole::Guest,
            _ => self == TokenRole::Admin,
        }
    }
}

struct ProductRow {
    op: &'static str,
    permission: Permission,
    allowed: Allowed,
    call: fn() -> Call,
}

fn product_rows() -> Vec<ProductRow> {
    use Permission::{
        AdminAudit, AdminGroups, AdminJobs, AdminKeys, AdminMetadataSchemas, CreateSharedDrive,
    };
    let r = |op, permission, allowed, call| ProductRow {
        op,
        permission,
        allowed,
        call,
    };
    let strict = Allowed::Success;
    // An admin reaches the use case, which finds no such job or group.
    let unknown = Allowed::Or(&[404]);
    vec![
        r("createDrive", CreateSharedDrive, strict, || {
            Call::new(Method::POST, "/v1/drives").json(json!({"name": "Team"}))
        }),
        r("listAudit", AdminAudit, strict, || {
            Call::get("/v1/admin/audit")
        }),
        r("exportAudit", AdminAudit, strict, || {
            Call::get("/v1/admin/audit/export")
        }),
        r("verifyAudit", AdminAudit, strict, || {
            Call::new(Method::POST, "/v1/admin/audit/verify").json(json!({}))
        }),
        r("listJobs", AdminJobs, strict, || {
            Call::get("/v1/admin/jobs?state=dead")
        }),
        r("requeueJob", AdminJobs, unknown, || {
            Call::new(
                Method::POST,
                "/v1/admin/jobs/00000000-0000-0000-0000-00000000beef/requeue",
            )
        }),
        r("keyStatus", AdminKeys, strict, || {
            Call::get("/v1/admin/keys")
        }),
        r("rotateKeys", AdminKeys, strict, || {
            Call::new(Method::POST, "/v1/admin/keys/rotate")
        }),
        // Without its confirmation a tenant shred is refused.
        r("shredKeys", AdminKeys, Allowed::Or(&[400]), || {
            Call::new(Method::POST, "/v1/admin/keys/shred").json(json!({"target": "tenant"}))
        }),
        r("listGroups", AdminGroups, strict, || {
            Call::get("/v1/admin/groups")
        }),
        r("createGroup", AdminGroups, strict, || {
            Call::new(Method::POST, "/v1/admin/groups").json(json!({"name": "Finance"}))
        }),
        r("deleteGroup", AdminGroups, unknown, || {
            Call::new(
                Method::DELETE,
                "/v1/admin/groups/00000000-0000-0000-0000-00000000beef",
            )
        }),
        r("listGroupMembers", AdminGroups, unknown, || {
            Call::get("/v1/admin/groups/00000000-0000-0000-0000-00000000beef/members")
        }),
        r("putGroupMember", AdminGroups, unknown, || {
            Call::new(
                Method::PUT,
                "/v1/admin/groups/00000000-0000-0000-0000-00000000beef/members/bob",
            )
        }),
        r("removeGroupMember", AdminGroups, unknown, || {
            Call::new(
                Method::DELETE,
                "/v1/admin/groups/00000000-0000-0000-0000-00000000beef/members/bob",
            )
        }),
        r(
            "registerMetadataSchema",
            AdminMetadataSchemas,
            strict,
            || {
                Call::new(Method::POST, "/v1/metadata-schemas")
                    .json(json!({"namespace": "legal.contract", "schema": {"type": "object"}}))
            },
        ),
    ]
    .into_iter()
    .chain(hook_product_rows())
    .chain(usage_product_rows())
    .chain(retention_product_rows())
    .chain(ai_product_rows())
    .collect()
}

/// Retention policies (`drive.admin.retention`) and legal holds (`drive.admin.legal_hold`,
/// which the matrix's admin has been granted).
fn retention_product_rows() -> Vec<ProductRow> {
    use Permission::{AdminLegalHold, AdminRetention};
    const NODE: &str = "00000000-0000-0000-0000-00000000beef";
    const HOLD: &str = "/v1/admin/legal-holds/00000000-0000-0000-0000-00000000beef";
    let r = |op, permission, allowed, call| ProductRow {
        op,
        permission,
        allowed,
        call,
    };
    let strict = Allowed::Success;
    let unknown = Allowed::Or(&[404]);
    vec![
        r("listRetentionPolicies", AdminRetention, strict, || {
            Call::get("/v1/admin/retention/policies")
        }),
        r("getRetentionPolicy", AdminRetention, strict, || {
            Call::get("/v1/admin/retention/policies/tenant")
        }),
        r("previewRetentionPolicy", AdminRetention, strict, || {
            Call::new(Method::POST, "/v1/admin/retention/policies/preview")
                .json(json!({"scope": "tenant", "rules": {"trashDays": 7}}))
        }),
        r("putRetentionPolicy", AdminRetention, strict, || {
            Call::new(Method::PUT, "/v1/admin/retention/policies/tenant")
                .json(json!({"rules": {"trashDays": "forever"}}))
        }),
        r("cancelRetentionChange", AdminRetention, unknown, || {
            Call::new(
                Method::DELETE,
                "/v1/admin/retention/policies/tenant/pending",
            )
        }),
        r("listLegalHolds", AdminLegalHold, strict, || {
            Call::get("/v1/admin/legal-holds")
        }),
        r("placeLegalHold", AdminLegalHold, unknown, || {
            Call::new(Method::POST, "/v1/admin/legal-holds")
                .json(json!({"name": "Case", "reason": "suit", "targets": [{"nodeId": NODE}]}))
        }),
        r("getLegalHold", AdminLegalHold, unknown, || Call::get(HOLD)),
        r("listLegalHoldTargets", AdminLegalHold, unknown, || {
            Call::get(format!("{HOLD}/targets"))
        }),
        r("addLegalHoldTargets", AdminLegalHold, unknown, || {
            Call::new(Method::POST, format!("{HOLD}/targets"))
                .json(json!({"targets": [{"nodeId": NODE}]}))
        }),
        r("releaseLegalHold", AdminLegalHold, unknown, || {
            Call::new(Method::POST, format!("{HOLD}/release"))
                .json(json!({"reason": "settled", "confirmName": "Case"}))
        }),
    ]
}

/// Tenant usage administration (`drive.admin.quotas`, quotas Q15). A cap names a subject the
/// matrix tenant may not have as a user: 422 `invalid_subject` past the check.
fn usage_product_rows() -> Vec<ProductRow> {
    let r = |op, allowed, call| ProductRow {
        op,
        permission: Permission::AdminQuotas,
        allowed,
        call,
    };
    let strict = Allowed::Success;
    let subject = Allowed::Or(&[422]);
    vec![
        r("getAdminUsage", strict, || Call::get("/v1/admin/usage")),
        r("listUserUsage", strict, || {
            Call::get("/v1/admin/usage/users")
        }),
        r("putUserCap", subject, || {
            Call::new(Method::PUT, "/v1/admin/usage/users/bob/cap").json(json!({"capBytes": 5}))
        }),
        r("deleteUserCap", subject, || {
            Call::new(Method::DELETE, "/v1/admin/usage/users/bob/cap")
        }),
        r("refreshPlan", strict, || {
            Call::new(Method::POST, "/v1/admin/usage/refresh-plan")
        }),
        r("listUsageSnapshots", strict, || {
            Call::get("/v1/admin/usage/snapshots")
        }),
    ]
}

/// The organization's consent to AI processing (`drive.admin.ai`). The matrix's operator has the
/// feature off: 404 `ai_off` past the check.
fn ai_product_rows() -> Vec<ProductRow> {
    let r = |op, call| ProductRow {
        op,
        permission: Permission::AdminAi,
        allowed: Allowed::Or(&[404]),
        call,
    };
    vec![
        r("getAdminAi", || Call::get("/v1/admin/ai")),
        r("putAdminAi", || {
            Call::new(Method::PUT, "/v1/admin/ai").json(json!({"enabled": false}))
        }),
    ]
}

/// Phase 5 hook administration (`drive.admin.hooks`): unknown IDs reach the use case and are
/// 404.
fn hook_product_rows() -> Vec<ProductRow> {
    let r = |op, allowed, call| ProductRow {
        op,
        permission: Permission::AdminHooks,
        allowed,
        call,
    };
    let strict = Allowed::Success;
    let unknown = Allowed::Or(&[404]);
    vec![
        r("uploadHookComponent", strict, || {
            Call::new(Method::POST, "/v1/hooks?name=probe")
                .header("content-type", "application/wasm")
                .bytes(b"\0asm")
        }),
        r("listHookComponents", strict, || Call::get("/v1/hooks")),
        r("getHookComponent", unknown, || {
            Call::get("/v1/hooks/00000000-0000-0000-0000-00000000beef")
        }),
        r("testHookComponent", unknown, || {
            Call::new(
                Method::POST,
                "/v1/hooks/00000000-0000-0000-0000-00000000beef/test?name=a.txt",
            )
            .bytes(b"sample")
        }),
        r("listHookRuns", unknown, || {
            Call::get("/v1/hooks/00000000-0000-0000-0000-00000000beef/runs")
        }),
        r("listHookBindings", strict, || {
            Call::get("/v1/hook-bindings")
        }),
        r("createHookBinding", unknown, || {
            Call::new(Method::POST, "/v1/hook-bindings").json(json!({
                "componentId": "00000000-0000-0000-0000-00000000beef",
                "trigger": "pre_commit"
            }))
        }),
        r("updateHookBinding", unknown, || {
            Call::new(
                Method::PATCH,
                "/v1/hook-bindings/00000000-0000-0000-0000-00000000beef",
            )
            .json(json!({"enabled": true}))
        }),
        r("deleteHookBinding", unknown, || {
            Call::new(
                Method::DELETE,
                "/v1/hook-bindings/00000000-0000-0000-0000-00000000beef",
            )
        }),
    ]
}

/// Tenant-wide and caller-scoped operations whose rule is the caller's role, not a permission
/// (labels spec, decision C13; access-keys spec): which token roles may call each.
struct CatalogRow {
    op: &'static str,
    allowed_roles: &'static [TokenRole],
    allowed: Allowed,
    call: fn() -> Call,
}

fn catalog_rows() -> Vec<CatalogRow> {
    use TokenRole::{Admin, Guest, Member};
    let r = |op, allowed_roles, allowed, call| CatalogRow {
        op,
        allowed_roles,
        allowed,
        call,
    };
    let everyone: &'static [TokenRole] = &[Admin, Member, Guest];
    let unknown = Allowed::Or(&[404]);
    vec![
        // Every member and guest reads the tenant's figure and their own (quotas Q15).
        r("getUsage", everyone, Allowed::Success, || {
            Call::get("/v1/usage")
        }),
        r("listLabels", everyone, Allowed::Success, || {
            Call::get("/v1/labels")
        }),
        r("createLabel", &[Admin, Member], Allowed::Success, || {
            Call::new(Method::POST, "/v1/labels")
                .json(json!({"name": "finance", "color": "#2e7d32"}))
        }),
        r("updateLabel", &[Admin], unknown, || {
            Call::new(
                Method::PATCH,
                "/v1/labels/00000000-0000-0000-0000-00000000beef",
            )
            .json(json!({"color": "#000000"}))
        }),
        r("deleteLabel", &[Admin], unknown, || {
            Call::new(
                Method::DELETE,
                "/v1/labels/00000000-0000-0000-0000-00000000beef",
            )
        }),
        r("listMetadataSchemas", everyone, Allowed::Success, || {
            Call::get("/v1/metadata-schemas")
        }),
        r("getMetadataSchema", everyone, unknown, || {
            Call::get("/v1/metadata-schemas/legal.contract")
        }),
        // Access keys (access-keys spec): guests hold no credential; anyone revokes their own,
        // and a key nobody issued is 404 to every role.
        r("listAccessKeys", everyone, Allowed::Success, || {
            Call::get("/v1/access-keys")
        }),
        r(
            "createAccessKey",
            &[Admin, Member],
            Allowed::Success,
            || {
                Call::new(Method::POST, "/v1/access-keys")
                    .json(json!({"kind": "webdav", "label": "laptop"}))
            },
        ),
        r("revokeAccessKey", everyone, unknown, || {
            Call::new(Method::DELETE, "/v1/access-keys/RDKAAAAAAAAAAAAAAAAA")
        }),
    ]
}

/// The label catalog and schema reads: every member lists labels and reads schemas; admins and
/// members create labels, guests do not; only admins rename, recolor and delete them.
#[tokio::test]
async fn catalog_operations_answer_by_the_tokens_role() {
    let mut out = Outcome::default();
    for row in catalog_rows() {
        for role in TokenRole::ALL {
            let world = FakeWorld::new();
            let auth = FakeAuthenticator::default();
            auth.insert(TOKEN, role.ctx(&world));
            let app = app_for(&world, auth);
            let reply = send(&app, TOKEN, &(row.call)()).await;
            if !out.answered(row.op, reply.status) {
                continue;
            }
            let expect = if row.allowed_roles.contains(&role) {
                Expect::Allowed
            } else {
                Expect::Forbidden
            };
            if let Err(why) = judge(expect, row.allowed, &reply) {
                out.failures.push(format!("{} as {role:?}: {why}", row.op));
            }
        }
    }
    out.finish("catalog table");
}

/// Task 3.5: product permissions come from the token's roles; a guest creates no shared drive
/// and only an admin reads the audit log. Missing ones answer 403 and never reach a resource.
#[tokio::test]
async fn product_operations_answer_by_the_tokens_permissions() {
    let mut out = Outcome::default();
    for row in product_rows() {
        for role in TokenRole::ALL {
            let world = FakeWorld::new();
            provision_keys(&world).await;
            let auth = FakeAuthenticator::default();
            auth.insert(TOKEN, role.ctx(&world));
            let app = app_for(&world, auth);
            let reply = send(&app, TOKEN, &(row.call)()).await;
            if !out.answered(row.op, reply.status) {
                continue;
            }
            let expect = if role.holds(row.permission) {
                Expect::Allowed
            } else {
                Expect::Forbidden
            };
            if let Err(why) = judge(expect, row.allowed, &reply) {
                out.failures.push(format!("{} as {role:?}: {why}", row.op));
            }
        }
    }
    out.finish("product table");
}

/// Caller-scoped operations answer every role, each with what it may see, and an upload
/// session belongs to its creator alone: anyone else gets 404, whatever their level on the
/// target folder.
#[tokio::test]
async fn caller_scoped_operations_and_upload_sessions() {
    let mut out = Outcome::default();
    for role in NodeRole::ALL {
        let f = NodeFixture::new(&Backend::Fake, role).await;
        let start = send(&f.app, TOKEN, &Call::get("/v1/changes/start-cursor")).await;
        let cursor = start.body["cursor"].as_str().unwrap_or_default().to_owned();
        let session = f
            .prepare(Some(Setup::UploadSession))
            .await
            .unwrap()
            .unwrap();
        let creator = role == NodeRole::DriveOwner;
        let rows: Vec<(&'static str, Call, Expect)> = vec![
            (
                "startCursor",
                Call::get("/v1/changes/start-cursor"),
                Expect::Allowed,
            ),
            (
                "listChanges",
                Call::get(format!("/v1/changes?cursor={cursor}")),
                Expect::Allowed,
            ),
            ("listDrives", Call::get("/v1/drives"), Expect::Allowed),
            (
                "listSharedWithMe",
                Call::get("/v1/shared-with-me"),
                Expect::Allowed,
            ),
            ("getMe", Call::get("/v1/me"), Expect::Allowed),
            (
                "uploadOptions",
                Call::new(Method::OPTIONS, "/v1/uploads"),
                Expect::Allowed,
            ),
            (
                "uploadOffset",
                Call::new(Method::HEAD, session.clone()).header("tus-resumable", "1.0.0"),
                if creator {
                    Expect::Allowed
                } else {
                    Expect::NotFound
                },
            ),
            (
                "appendChunk",
                Call::new(Method::PATCH, session.clone())
                    .header("tus-resumable", "1.0.0")
                    .header("content-type", "application/offset+octet-stream")
                    .header("content-length", "3")
                    .header("upload-offset", "0")
                    .bytes(b"abc"),
                if creator {
                    Expect::Allowed
                } else {
                    Expect::NotFound
                },
            ),
            (
                "terminateUpload",
                Call::new(Method::DELETE, session.clone()).header("tus-resumable", "1.0.0"),
                if creator {
                    Expect::Allowed
                } else {
                    Expect::NotFound
                },
            ),
        ];
        for (op, call, expect) in rows {
            let reply = send(&f.app, TOKEN, &call).await;
            if !out.answered(op, reply.status) {
                continue;
            }
            if let Err(why) = judge(expect, Allowed::Success, &reply) {
                out.failures.push(format!("{op} as {role:?}: {why}"));
            }
        }
        let _ = (&f.world, &f.drive_owner);
    }
    out.finish("caller-scoped table");
}

// ---------------------------------------------------------------------------------------------
// The operator API (tui-console K11): one permission, `drive.operator.read`, held in the
// operator organization, plus the `rustdrive:admin` scope. No tenant role reaches it. The table
// runs through the real `Authenticator`: over identities shaped like Pyloros' tokens in
// `cargo test`, and over real tokens verified by `PylorosAuth` when
// `tests/pyloros/authz_matrix.py` provides them.

/// Who calls an operator endpoint, as `tests/pyloros/authz_matrix.py` creates them in Pyloros:
/// `acme` stands for any customer organization, `ops` for `operator.org_id`. Every token but
/// [`Self::OperatorWithoutAdminScope`]'s carries `rustdrive:admin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OperatorRole {
    Guest,
    Member,
    /// A tenant admin: every product permission.
    TenantAdmin,
    /// A tenant admin holding the `operator` role, and so `drive.operator.read`, in their own
    /// organization.
    SelfGrantedAdmin,
    /// An admin of the operator organization without the `operator` role.
    OpsAdmin,
    /// The operator, whose token lacks `rustdrive:admin`.
    OperatorWithoutAdminScope,
    /// A member of `acme` (their primary organization) holding the `operator` role in `ops`.
    Operator,
}

impl OperatorRole {
    const ALL: [Self; 7] = [
        Self::Guest,
        Self::Member,
        Self::TenantAdmin,
        Self::SelfGrantedAdmin,
        Self::OpsAdmin,
        Self::OperatorWithoutAdminScope,
        Self::Operator,
    ];

    /// The caller's name in `RUSTDRIVE_TEST_OPERATOR_TOKENS`, and its fake token.
    fn token(self) -> &'static str {
        match self {
            Self::Guest => "guest",
            Self::Member => "member",
            Self::TenantAdmin => "tenant-admin",
            Self::SelfGrantedAdmin => "self-granted-admin",
            Self::OpsAdmin => "ops-admin",
            Self::OperatorWithoutAdminScope => "operator-without-admin-scope",
            Self::Operator => "operator",
        }
    }

    /// What `ClaimMapper` makes of the caller's Pyloros token.
    fn identity(self) -> rustdrive_application::ports::auth::Identity {
        use rustdrive_domain::{InstallPermission, OrgId, Scope};
        let operator_read = || BTreeSet::from([InstallPermission::OperatorRead]);
        let (primary, held) = match self {
            Self::Guest => ("acme", vec![("acme", grants(Role::Guest))]),
            Self::Member => ("acme", vec![("acme", grants(Role::Member))]),
            Self::TenantAdmin => ("acme", vec![("acme", grants(Role::Admin))]),
            Self::SelfGrantedAdmin => {
                let mut admin = grants(Role::Admin);
                admin.install = operator_read();
                ("acme", vec![("acme", admin)])
            }
            Self::OpsAdmin => ("ops", vec![("ops", grants(Role::Admin))]),
            Self::OperatorWithoutAdminScope | Self::Operator => {
                let operator = rustdrive_application::ports::auth::Grants {
                    install: operator_read(),
                    ..Default::default()
                };
                (
                    "acme",
                    vec![("acme", grants(Role::Member)), ("ops", operator)],
                )
            }
        };
        let mut scopes: BTreeSet<Scope> = Scope::ALL.into_iter().collect();
        if self == Self::OperatorWithoutAdminScope {
            scopes.remove(&Scope::Admin);
        }
        let org_grants: std::collections::BTreeMap<OrgId, _> = held
            .into_iter()
            .map(|(org, g)| (OrgId::new(org), g))
            .collect();
        rustdrive_application::ports::auth::Identity {
            subject: SubjectId::new(self.token()),
            primary_org: Some(OrgId::new(primary)),
            orgs: org_grants.keys().cloned().collect(),
            org_grants,
            global_grants: None,
            scopes,
            role_claims_present: true,
        }
    }

    /// The answer's status and problem code with the operator API on.
    fn expected(self) -> (u16, &'static str) {
        match self {
            Self::Operator => (200, ""),
            Self::OperatorWithoutAdminScope => (403, "insufficient_scope"),
            _ => (403, "forbidden"),
        }
    }
}

/// A role's grants as Pyloros' role table gives them: the role, and its catalog permissions.
fn grants(role: Role) -> rustdrive_application::ports::auth::Grants {
    let permissions = match role {
        Role::Admin => Permission::ALL.into_iter().collect(),
        Role::Member => BTreeSet::from([Permission::CreateSharedDrive]),
        Role::Guest => BTreeSet::new(),
    };
    rustdrive_application::ports::auth::Grants {
        roles: BTreeSet::from([role]),
        permissions,
        ..Default::default()
    }
}

fn operator_rows() -> [(&'static str, &'static str); 9] {
    [
        ("getOperatorOverview", "/v1/operator/overview"),
        ("listOperatorShards", "/v1/operator/shards"),
        ("listOperatorTenants", "/v1/operator/tenants"),
        ("getOperatorTenant", "/v1/operator/tenants/org-a"),
        ("listOperatorMoves", "/v1/operator/moves"),
        (
            "getOperatorMove",
            "/v1/operator/moves/00000000-0000-0000-0000-00000000beef",
        ),
        ("getOperatorUsage", "/v1/operator/usage"),
        ("getOperatorUsageSnapshots", "/v1/operator/usage/snapshots"),
        ("getOperatorJobs", "/v1/operator/jobs"),
    ]
}

/// Operator services over empty fakes holding organization `org-a`'s placement.
fn operator_services() -> Arc<rustdrive_application::operator::OperatorServices> {
    use rustdrive_application::fakes::tenant_directory::FakeTenantDirectory;
    use rustdrive_application::fakes::{FakeClock, FakeIds, FakeOperatorCatalog};
    use rustdrive_application::operator::{AnswerCache, NodeInfo, OperatorServices};
    use rustdrive_application::ports::Clock as _;
    use rustdrive_domain::shard::{Placement, PlacementEpoch, PlacementState, ShardId};
    let directory = FakeTenantDirectory::new(Arc::new(FakeIds::default()));
    directory.put_placement(Placement {
        tenant: rustdrive_domain::TenantId::from_uuid(uuid::Uuid::from_u128(1)),
        org: rustdrive_domain::OrgId::new("org-a"),
        short_id: "000000000001".into(),
        shard: ShardId::parse("s0").unwrap(),
        epoch: PlacementEpoch(1),
        state: PlacementState::Active,
    });
    let clock = Arc::new(FakeClock::default());
    Arc::new(OperatorServices {
        catalog: Arc::new(FakeOperatorCatalog::default()),
        directory: Arc::new(directory),
        shards: Vec::new(),
        shard_timeout: Duration::from_secs(5),
        probe_timeout: Duration::from_secs(1),
        node: NodeInfo {
            version: "test".into(),
            roles: Vec::new(),
            started_at: clock.now(),
        },
        clock,
        cache: AnswerCache::disabled(),
        limit: None,
    })
}

/// Resolves every organization to the world's tenant, so a denial is audited there.
#[derive(Debug)]
struct OneTenant(rustdrive_domain::TenantId);

#[async_trait]
impl rustdrive_application::auth::TenantResolver for OneTenant {
    async fn resolve(
        &self,
        _: &rustdrive_application::auth::Caller,
    ) -> Result<rustdrive_domain::TenantId, rustdrive_application::AppError> {
        Ok(self.0)
    }
}

/// The token verifier, the operator organization, and each caller's token.
struct OperatorCallers {
    tokens: Arc<dyn rustdrive_application::ports::auth::AuthPort>,
    org: rustdrive_domain::OrgId,
    bearer: std::collections::BTreeMap<String, String>,
}

impl OperatorCallers {
    /// Identities shaped like Pyloros' tokens, the operator organization `ops`.
    fn fake() -> Self {
        let port = rustdrive_application::fakes::FakeAuthPort::default();
        for role in OperatorRole::ALL {
            port.insert(role.token(), role.identity());
        }
        Self {
            tokens: Arc::new(port),
            org: rustdrive_domain::OrgId::new("ops"),
            bearer: OperatorRole::ALL
                .iter()
                .map(|r| (r.token().to_owned(), r.token().to_owned()))
                .collect(),
        }
    }

    /// Real tokens from `tests/pyloros/authz_matrix.py`, verified against its Pyloros with the
    /// service client as the roles client; `None` (with a notice) when they are not provided.
    fn pyloros() -> Option<Self> {
        let required = env("RUSTDRIVE_REQUIRE_PYLOROS").is_some();
        let (Some(issuer), Some(org), Some(tokens)) = (
            env("RUSTDRIVE_TEST_PYLOROS_ISSUER"),
            env("RUSTDRIVE_TEST_OPERATOR_ORG"),
            env("RUSTDRIVE_TEST_OPERATOR_TOKENS"),
        ) else {
            assert!(
                !required,
                "RUSTDRIVE_REQUIRE_PYLOROS is set but the operator table's issuer, \
                 organization or tokens are not"
            );
            eprintln!("operator table skipped on Pyloros: its tokens are not provided");
            return None;
        };
        let audience = env("RUSTDRIVE_TEST_PYLOROS_AUDIENCE").expect("the token audience");
        let roles_client = env("RUSTDRIVE_TEST_PYLOROS_CLIENT_ID").expect("the roles client");
        let config = rustdrive_auth_pyloros::PylorosConfig::new(&issuer, &audience, &roles_client);
        Some(Self {
            tokens: Arc::new(rustdrive_auth_pyloros::PylorosAuth::new(config).unwrap()),
            org: rustdrive_domain::OrgId::new(org),
            bearer: serde_json::from_str(&tokens).expect("a JSON object of tokens"),
        })
    }

    fn bearer(&self, role: OperatorRole) -> &str {
        self.bearer
            .get(role.token())
            .unwrap_or_else(|| panic!("no token for {role:?}"))
    }

    /// The router with the operator API on (`operator.org_id` set) or off.
    fn app(&self, enabled: bool) -> axum::Router {
        let world = FakeWorld::new();
        let mut auth = rustdrive_application::auth::Authenticator::new(
            self.tokens.clone(),
            Arc::new(OneTenant(world.tenant())),
        );
        if enabled {
            auth = auth.with_operator_org(self.org.clone());
        }
        let state = AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(world.services.clone())),
        };
        let health = ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        };
        rustdrive_http::router_with_operator(
            health,
            state,
            rustdrive_http::PageTokens::ephemeral(),
            enabled.then(operator_services),
        )
    }

    /// Every caller on every operator operation, with the API on and off. On: only an operator
    /// (`drive.operator.read` in the operator organization and `rustdrive:admin`) gets 200; a
    /// token without the admin scope is `insufficient_scope`, anyone else `forbidden`; an
    /// unknown move answers 404 to the operator alone, so nobody else learns whether it exists.
    /// Off: every caller gets 404 `not_found`, as for any unknown path.
    async fn run(&self) -> Vec<String> {
        let mut failures = Vec::new();
        for enabled in [true, false] {
            let app = self.app(enabled);
            for (op, path) in operator_rows() {
                for role in OperatorRole::ALL {
                    let reply = send(&app, self.bearer(role), &Call::get(path)).await;
                    let (want, code) = match (enabled, role.expected()) {
                        (false, _) => (404, "not_found"),
                        (true, (200, _)) if op == "getOperatorMove" => (404, "not_found"),
                        (true, expected) => expected,
                    };
                    let code_ok = code.is_empty() || reply.body["code"] == code;
                    if reply.status.as_u16() != want || !code_ok {
                        failures.push(format!(
                            "{op} as {role:?} (API {}): {} {}",
                            if enabled { "on" } else { "off" },
                            reply.status,
                            reply.body
                        ));
                    }
                }
            }
        }
        failures
    }
}

#[tokio::test]
async fn operator_operations_answer_to_operators_only() {
    let failures = OperatorCallers::fake().run().await;
    assert!(
        failures.is_empty(),
        "operator table:\n{}",
        failures.join("\n")
    );
}

/// The same table on real tokens: the `operator` role's `drive.operator.read` reaches
/// `Grants.install` through Pyloros' claims and `ClaimMapper`, counts in the operator
/// organization only, and never in a tenant admin's own organization.
#[tokio::test]
async fn operator_operations_answer_to_operators_only_on_pyloros() {
    let Some(callers) = OperatorCallers::pyloros() else {
        return;
    };
    let failures = callers.run().await;
    assert!(
        failures.is_empty(),
        "operator table on Pyloros:\n{}",
        failures.join("\n")
    );
}

// ---------------------------------------------------------------------------------------------
// Coverage.

/// Public token routes: no caller role is involved, the token alone decides (their negative
/// tests are in the share-link and file-request suites).
const TOKEN_ADDRESSED: [&str; 5] = [
    "openLink",
    "downloadLinkContent",
    "getLinkThumbnail",
    "openFileRequest",
    "uploadToFileRequest",
];

/// Phase-4a contract stubs answering 501 to every authenticated caller (tested in
/// `protocol_credentials.rs`). W2-S3-READ replaces each with a row when it implements it.
const PHASE_4A_STUBS: [&str; 3] = [
    "listBucketAliases",
    "createBucketAlias",
    "deleteBucketAlias",
];

/// Phase-5 operations whose authorization is covered by their own suites rather than this
/// matrix: `changes_watch.rs`, `webhooks.rs` and `admin_egress.rs`.
const PHASE_5_OWN_SUITES: [&str; 10] = [
    "watchChanges",
    "listWebhooks",
    "createWebhook",
    "getWebhook",
    "updateWebhook",
    "deleteWebhook",
    "listWebhookDeliveries",
    "replayWebhook",
    "getEgressAllowlist",
    "putEgressAllowlist",
];

/// Phase-6 contract stubs (tested in `phase6_stubs.rs`). Each wave-2 stream covers its
/// operations' authorization in its own suite (`ipfs.rs`, `storage.rs`, `arweave.rs`,
/// `sites.rs`, the anchoring and credits tests) and removes them here.
const PHASE_6_STUBS: [&str; 13] = [
    "pinFile",
    "unpinFile",
    "getFileStorage",
    "archiveFile",
    "publishSite",
    "getFolderSite",
    "unpublishSite",
    "listSites",
    "getRemotePinning",
    "putRemotePinning",
    "getCredits",
    "getAuditAnchoring",
    "putAuditAnchoring",
];

/// Every operation of the OpenAPI document is in a table above, token-addressed or a stub.
#[test]
fn every_operation_has_a_row() {
    let doc: Value =
        serde_json::from_str(include_str!("../../../../openapi/rustdrive.json")).unwrap();
    let mut covered: BTreeSet<&str> = node_rows().iter().map(|r| r.op).collect();
    covered.extend(drive_rows().iter().map(|r| r.op));
    covered.extend(product_rows().iter().map(|r| r.op));
    covered.extend(catalog_rows().iter().map(|r| r.op));
    covered.extend(operator_rows().iter().map(|r| r.0));
    covered.extend([
        "startCursor",
        "listChanges",
        "listDrives",
        "listSharedWithMe",
        "getMe",
        "uploadOptions",
        "uploadOffset",
        "appendChunk",
        "terminateUpload",
    ]);
    covered.extend(TOKEN_ADDRESSED);
    covered.extend(PHASE_4A_STUBS);
    covered.extend(PHASE_5_OWN_SUITES);
    covered.extend(PHASE_6_STUBS);
    let mut missing = Vec::new();
    for item in doc["paths"].as_object().unwrap().values() {
        for op in item.as_object().unwrap().values() {
            if let Some(id) = op["operationId"].as_str()
                && !covered.contains(id)
            {
                missing.push(id.to_owned());
            }
        }
    }
    assert!(
        missing.is_empty(),
        "operations without a matrix row: {missing:?}"
    );
}
