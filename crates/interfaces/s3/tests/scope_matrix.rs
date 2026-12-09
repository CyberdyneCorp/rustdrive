//! Task 2.8: the credential-scope denial matrix. Every supported S3 operation is sent with a
//! key of each scope (none, read-only, folder root, both) against an object inside and one
//! outside the key's folder, each cell on a fresh world:
//!
//! - outside a folder-scoped key's folder, the object does not exist for the key: `404`
//!   (`NoSuchKey`, `NoSuchUpload`), absent from listings, a delete that trashes nothing; a
//!   `ListObjectsV2` whose prefix lies wholly outside the folder is `403 AccessDenied`
//!   (access-keys spec, "Folder-scoped key reaches only its subtree");
//! - a write through a read-only key is `403 AccessDenied`;
//! - anything else succeeds, as for the unrestricted key.
//!
//! A refused cell changes nothing (no node, version, metadata, multipart state or event other
//! than the audit record), and a refusal that names an object writes `authz.denied`. Runs
//! against either authorization fake (`RUSTDRIVE_TEST_AUTHZ=rebac`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response};
use hmac::{Hmac, KeyInit, Mac};
use http_body_util::BodyExt;
use rustdrive_application::UnitOfWork;
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld, TestAuthz};
use rustdrive_application::ports::Clock;
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::sharing::grants::{self, NewGrant};
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_domain::{
    BucketAlias, CredentialSecret, DriveSlug, EventKind, KeyId, NodeId, ShareRole, Subject,
    SubjectId,
};
use rustdrive_s3::{S3Gateway, S3Settings, router};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const REGION: &str = "us-east-1";
const HOST: &str = "s3.test";

// ---------------------------------------------------------------------------------------------
// The matrix.

/// Where the object a cell names lies, relative to the folder `in`.
#[derive(Debug, Clone, Copy)]
enum Place {
    In,
    Out,
}

impl Place {
    fn dir(self) -> &'static str {
        match self {
            Place::In => "in",
            Place::Out => "out",
        }
    }
}

/// A key's scope; a folder scope is rooted at `in`.
#[derive(Debug, Clone, Copy)]
struct KeyScope {
    name: &'static str,
    read_only: bool,
    folder: bool,
}

const SCOPES: [KeyScope; 4] = [
    KeyScope {
        name: "none",
        read_only: false,
        folder: false,
    },
    KeyScope {
        name: "read-only",
        read_only: true,
        folder: false,
    },
    KeyScope {
        name: "folder",
        read_only: false,
        folder: true,
    },
    KeyScope {
        name: "both",
        read_only: true,
        folder: true,
    },
];

/// What a cell must answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cell {
    Allowed,
    Denied,
    Hidden,
}

/// Outside the folder comes first: the key cannot even see the object, so whether it may
/// write it does not arise.
fn expected(scope: KeyScope, place: Place, writes: bool) -> Cell {
    if scope.folder && matches!(place, Place::Out) {
        Cell::Hidden
    } else if scope.read_only && writes {
        Cell::Denied
    } else {
        Cell::Allowed
    }
}

/// How a hidden object shows.
#[derive(Debug, Clone, Copy)]
enum Hidden {
    /// This status and S3 code (`None`: a `HEAD`, which has no body), whether or not the key
    /// exists.
    Refused(u16, Option<&'static str>),
    /// The operation's success status, without the object's marker in the body.
    Unlisted,
    /// This status, with nothing changed (deletes answer as for a missing key).
    NoEffect(u16),
}

/// One S3 operation of the matrix.
struct Op {
    name: &'static str,
    writes: bool,
    /// `false` for bucket operations, which name no object: run once, as `In`.
    placed: bool,
    call: fn(&Fixture, Place) -> Call,
    /// The success status.
    ok: u16,
    /// Text a success body holds (a listed key, an upload ID).
    marker: Option<fn(&Fixture, Place) -> String>,
    /// The status of a read-only refusal: `403`, or `200` for `DeleteObjects`, which reports
    /// each key's `AccessDenied` in the body.
    denied: u16,
    hidden: Hidden,
}

impl Op {
    const fn read(name: &'static str, call: fn(&Fixture, Place) -> Call, hidden: Hidden) -> Self {
        Self {
            name,
            writes: false,
            placed: true,
            call,
            ok: 200,
            marker: None,
            denied: 403,
            hidden,
        }
    }

    const fn write(name: &'static str, call: fn(&Fixture, Place) -> Call, hidden: Hidden) -> Self {
        Self {
            writes: true,
            ..Self::read(name, call, hidden)
        }
    }

    const fn ok(mut self, status: u16) -> Self {
        self.ok = status;
        self
    }

    const fn marked(mut self, marker: fn(&Fixture, Place) -> String) -> Self {
        self.marker = Some(marker);
        self
    }

    const fn unplaced(mut self) -> Self {
        self.placed = false;
        self
    }

    fn places(&self) -> &'static [Place] {
        if self.placed {
            &[Place::In, Place::Out]
        } else {
            &[Place::In]
        }
    }
}

const NO_SUCH_KEY: Hidden = Hidden::Refused(404, Some("NoSuchKey"));
const NO_SUCH_UPLOAD: Hidden = Hidden::Refused(404, Some("NoSuchUpload"));
/// `GetObject` and `HeadObject` answer an unreadable key `403` whether or not it exists
/// (s3-api spec, "Read without permission"); so does a listing below a prefix outside the
/// key's folder.
const READ_DENIED: Hidden = Hidden::Refused(403, Some("AccessDenied"));

fn bucket_ops() -> Vec<Op> {
    vec![
        Op::read("ListBuckets", |_, _| Call::get("/", ""), Hidden::Unlisted)
            .marked(|_, _| "<Name>personal</Name>".into())
            .unplaced(),
        Op::read(
            "HeadBucket",
            |_, _| Call::new("HEAD", "/personal", ""),
            Hidden::Unlisted,
        )
        .unplaced(),
        Op::read(
            "GetBucketLocation",
            |_, _| Call::get("/personal", "location="),
            Hidden::Unlisted,
        )
        .unplaced(),
    ]
}

fn read_ops() -> Vec<Op> {
    vec![
        Op::read(
            "ListObjectsV2 (prefix)",
            |_, p| Call::get("/personal", &format!("list-type=2&prefix={}%2F", p.dir())),
            READ_DENIED,
        )
        .marked(listed_key),
        Op::read(
            "ListObjectsV2 (whole bucket)",
            |_, _| Call::get("/personal", "list-type=2"),
            Hidden::Unlisted,
        )
        .marked(listed_key),
        Op::read("GetObject", |_, p| Call::get(&object(p), ""), READ_DENIED),
        Op::read(
            "HeadObject",
            |_, p| Call::new("HEAD", &object(p), ""),
            Hidden::Refused(403, None),
        ),
        Op::read(
            "GetObjectTagging",
            |_, p| Call::get(&object(p), "tagging="),
            NO_SUCH_KEY,
        ),
        Op::read(
            "ListParts",
            |f, p| Call::get(&upload_path(p), &f.upload_query(p)),
            NO_SUCH_UPLOAD,
        )
        .marked(|_, _| "<PartNumber>1</PartNumber>".into()),
        Op::read(
            "ListMultipartUploads",
            |_, p| Call::get("/personal", &format!("prefix={}%2F&uploads=", p.dir())),
            Hidden::Unlisted,
        )
        .marked(|f, p| f.upload(p).0.clone()),
    ]
}

fn object_write_ops() -> Vec<Op> {
    vec![
        Op::write(
            "PutObject (new)",
            |_, p| Call::new("PUT", &format!("/personal/{}/new.txt", p.dir()), "").body(b"new"),
            NO_SUCH_KEY,
        ),
        Op::write(
            "PutObject (new version)",
            |_, p| Call::new("PUT", &object(p), "").body(b"again"),
            NO_SUCH_KEY,
        ),
        Op::write(
            "PutObject (folder marker)",
            |_, p| Call::new("PUT", &format!("/personal/{}/sub/", p.dir()), ""),
            NO_SUCH_KEY,
        ),
        Op::write(
            "CopyObject (destination)",
            |_, p| {
                Call::new("PUT", &format!("/personal/{}/copy.txt", p.dir()), "")
                    .header("x-amz-copy-source", "/personal/in/a.txt")
            },
            NO_SUCH_KEY,
        ),
        Op::write(
            "CopyObject (source)",
            |_, p| {
                Call::new("PUT", "/personal/in/copy.txt", "")
                    .header("x-amz-copy-source", &format!("/personal/{}/a.txt", p.dir()))
            },
            NO_SUCH_KEY,
        ),
        Op::write(
            "DeleteObject",
            |_, p| Call::new("DELETE", &object(p), ""),
            Hidden::NoEffect(204),
        )
        .ok(204),
        Op {
            denied: 200,
            ..Op::write(
                "DeleteObjects",
                |_, p| {
                    let xml = format!(
                        "<Delete><Object><Key>{}/a.txt</Key></Object></Delete>",
                        p.dir()
                    );
                    Call::new("POST", "/personal", "delete=").body(xml.as_bytes())
                },
                Hidden::NoEffect(200),
            )
            .marked(|_, _| "<Deleted>".into())
        },
        Op::write(
            "PutObjectTagging",
            |_, p| {
                let xml = "<Tagging><TagSet><Tag><Key>k</Key><Value>v</Value></Tag></TagSet>\
                           </Tagging>";
                Call::new("PUT", &object(p), "tagging=").body(xml.as_bytes())
            },
            NO_SUCH_KEY,
        ),
        Op::write(
            "DeleteObjectTagging",
            |_, p| Call::new("DELETE", &object(p), "tagging="),
            NO_SUCH_KEY,
        )
        .ok(204),
    ]
}

fn multipart_ops() -> Vec<Op> {
    vec![
        Op::write(
            "CreateMultipartUpload",
            |_, p| {
                Call::new(
                    "POST",
                    &format!("/personal/{}/new.bin", p.dir()),
                    "uploads=",
                )
            },
            NO_SUCH_KEY,
        ),
        Op::write(
            "UploadPart",
            |f, p| {
                let query = format!("partNumber=2&{}", f.upload_query(p));
                Call::new("PUT", &upload_path(p), &query).body(b"part two")
            },
            NO_SUCH_UPLOAD,
        ),
        Op::write(
            "UploadPartCopy",
            |f, p| {
                let query = format!("partNumber=2&{}", f.upload_query(p));
                Call::new("PUT", &upload_path(p), &query)
                    .header("x-amz-copy-source", &format!("/personal/{}/a.txt", p.dir()))
            },
            NO_SUCH_KEY,
        ),
        Op::write(
            "CompleteMultipartUpload",
            |f, p| {
                let etag = &f.upload(p).1;
                let xml = format!(
                    "<CompleteMultipartUpload><Part><PartNumber>1</PartNumber>\
                     <ETag>{etag}</ETag></Part></CompleteMultipartUpload>"
                );
                Call::new("POST", &upload_path(p), &f.upload_query(p)).body(xml.as_bytes())
            },
            NO_SUCH_UPLOAD,
        ),
        Op::write(
            "AbortMultipartUpload",
            |f, p| Call::new("DELETE", &upload_path(p), &f.upload_query(p)),
            NO_SUCH_UPLOAD,
        )
        .ok(204),
    ]
}

fn object(place: Place) -> String {
    format!("/personal/{}/a.txt", place.dir())
}

fn upload_path(place: Place) -> String {
    format!("/personal/{}/m.bin", place.dir())
}

fn listed_key(_: &Fixture, place: Place) -> String {
    format!("<Key>{}/a.txt</Key>", place.dir())
}

#[tokio::test]
async fn bucket_operations_answer_every_scope() {
    run(&bucket_ops()).await;
}

#[tokio::test]
async fn reads_are_confined_to_the_folder() {
    run(&read_ops()).await;
}

#[tokio::test]
async fn object_writes_need_a_writable_key_inside_the_folder() {
    run(&object_write_ops()).await;
}

#[tokio::test]
async fn multipart_writes_need_a_writable_key_inside_the_folder() {
    run(&multipart_ops()).await;
}

/// A scope narrows and never widens (access-keys spec, "Scope cannot exceed the user's own
/// access"): Bob, who can only read the folder `in` (a viewer grant, reached through the
/// bucket alias `shared-in`), cannot write it with a key of any scope, and each refusal is
/// audited and changes nothing.
#[tokio::test]
async fn no_scope_lets_a_viewer_write() {
    // Viewer grants exist in the `ReBAC` model only; the phase-1 rule knows drives.
    let h = Harness::over(FakeWorld::with_authz(TestAuthz::Rebac)).await;
    h.world.join("bob").await;
    let alice = h.world.ctx("alice");
    let grant = NewGrant {
        node: h.fixture.folder,
        subject: Subject::User(SubjectId::new("bob")),
        role: ShareRole::Viewer,
    };
    grants::grant(&h.world.services, &alice, grant)
        .await
        .unwrap();
    h.alias("shared-in").await;
    for (seed, root) in [(3, None), (4, Some(h.fixture.folder))] {
        let scope = CredentialScope {
            read_only: false,
            root,
        };
        let key = h.issue_for("bob", scope, seed);
        let read = h.send(&Call::get("/shared-in/a.txt", ""), &key).await;
        assert_eq!(read.status, 200, "{root:?}: {}", read.body);
        let before = h.snapshot().await;
        let write = Call::new("PUT", "/shared-in/a.txt", "").body(b"mine");
        let answer = h.send(&write, &key).await;
        assert_eq!(answer.status, 403, "{root:?}: {}", answer.body);
        assert!(answer.body.contains("AccessDenied"), "{}", answer.body);
        let after = h.snapshot().await;
        assert_eq!(after.state, before.state, "{root:?}");
        assert_eq!(after.denials, before.denials + 1, "{root:?}");
    }
}

/// A folder key cannot tell whether a key outside its folder exists: every operation naming
/// one answers `out/a.txt` (which exists) exactly as `out/none.txt` (which does not).
#[tokio::test]
async fn outside_the_folder_an_existing_key_answers_like_a_missing_one() {
    let h = Harness::new().await;
    let key = h.key(SCOPES[2]);
    let calls: [(&str, &str, &[u8]); 6] = [
        ("GET", "", b""),
        ("HEAD", "", b""),
        ("GET", "tagging=", b""),
        ("DELETE", "tagging=", b""),
        ("DELETE", "", b""),
        ("PUT", "", b"x"),
    ];
    for (method, query, body) in calls {
        let mut answers = Vec::new();
        for name in ["a.txt", "none.txt"] {
            let call = Call::new(method, &format!("/personal/out/{name}"), query).body(body);
            let answer = h.send(&call, &key).await;
            answers.push((answer.status, s3_code(&answer.body)));
        }
        assert_eq!(answers[0], answers[1], "{method} ?{query}");
    }
}

fn s3_code(body: &str) -> Option<String> {
    body.contains("<Code>").then(|| element(body, "Code"))
}

/// Every cell of `ops`; the failures are reported together, one line per cell.
async fn run(ops: &[Op]) {
    let mut failures = Vec::new();
    for op in ops {
        for scope in SCOPES {
            for &place in op.places() {
                if let Err(why) = cell(op, scope, place).await {
                    failures.push(format!("{} × {} × {place:?}: {why}", op.name, scope.name));
                }
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

async fn cell(op: &Op, scope: KeyScope, place: Place) -> Result<(), String> {
    let h = Harness::new().await;
    let key = h.key(scope);
    let before = h.snapshot().await;
    let answer = h.send(&(op.call)(&h.fixture, place), &key).await;
    let after = h.snapshot().await;
    let want = expected(scope, place, op.writes);
    let marker = op.marker.map(|m| m(&h.fixture, place));
    match want {
        Cell::Allowed => check_allowed(op, &answer, marker.as_deref()),
        Cell::Denied => check_denied(op, &answer),
        Cell::Hidden => check_hidden(op, &answer, marker.as_deref()),
    }?;
    if want != Cell::Allowed {
        check_refused(op, want, &before, &after)?;
    }
    Ok(())
}

fn check_allowed(op: &Op, answer: &Answer, marker: Option<&str>) -> Result<(), String> {
    expect_status(answer, op.ok)?;
    match marker {
        Some(m) if !answer.body.contains(m) => Err(format!("{m} missing in {}", answer.body)),
        _ => Ok(()),
    }
}

fn check_denied(op: &Op, answer: &Answer) -> Result<(), String> {
    expect_status(answer, op.denied)?;
    expect_text(answer, "AccessDenied")
}

fn check_hidden(op: &Op, answer: &Answer, marker: Option<&str>) -> Result<(), String> {
    match op.hidden {
        Hidden::Refused(status, code) => {
            expect_status(answer, status)?;
            code.map_or(Ok(()), |c| expect_text(answer, c))
        }
        Hidden::Unlisted => {
            expect_status(answer, op.ok)?;
            match marker {
                Some(m) if answer.body.contains(m) => Err(format!("{m} listed: {}", answer.body)),
                _ => Ok(()),
            }
        }
        Hidden::NoEffect(status) => {
            expect_status(answer, status)?;
            if answer.body.contains("<Error>") {
                return Err(format!("an error reveals the key: {}", answer.body));
            }
            Ok(())
        }
    }
}

/// A refusal changes nothing but the audit log, and one naming an object is audited.
fn check_refused(op: &Op, want: Cell, before: &Snapshot, after: &Snapshot) -> Result<(), String> {
    if before.state != after.state {
        return Err(format!(
            "a refused request changed state:\n{:?}\n{:?}",
            before.state, after.state
        ));
    }
    let names_an_object = !matches!(op.hidden, Hidden::Unlisted);
    let audited = after.denials > before.denials;
    if (want == Cell::Denied || names_an_object) && !audited {
        return Err("no authz.denied record".into());
    }
    Ok(())
}

fn expect_status(answer: &Answer, status: u16) -> Result<(), String> {
    if answer.status == status {
        Ok(())
    } else {
        Err(format!(
            "status {} (wanted {status}): {}",
            answer.status, answer.body
        ))
    }
}

fn expect_text(answer: &Answer, text: &str) -> Result<(), String> {
    if answer.body.contains(text) {
        Ok(())
    } else {
        Err(format!("{text} missing in {}", answer.body))
    }
}

// ---------------------------------------------------------------------------------------------
// The world each cell runs in.

/// Alice's personal drive with `in/a.txt` and `out/a.txt` (each tagged and with user
/// metadata), and an upload with one part at `in/m.bin` and at `out/m.bin`, all made with her
/// unrestricted key.
struct Fixture {
    folder: NodeId,
    /// Upload ID and the `ETag` of part 1, inside then outside.
    uploads: [(String, String); 2],
}

impl Fixture {
    fn upload(&self, place: Place) -> &(String, String) {
        match place {
            Place::In => &self.uploads[0],
            Place::Out => &self.uploads[1],
        }
    }

    fn upload_query(&self, place: Place) -> String {
        format!("uploadId={}", self.upload(place).0)
    }
}

struct Harness {
    world: FakeWorld,
    app: axum::Router,
    authenticator: Arc<FakeCredentialAuthenticator>,
    fixture: Fixture,
}

/// What a refused request must leave as it was.
#[derive(Debug, PartialEq)]
struct State {
    nodes: Vec<rustdrive_domain::Node>,
    versions: usize,
    /// Every metadata document, as sorted `Debug` strings (content, not only the count).
    metadata: Vec<String>,
    uploads: usize,
    parts: Vec<String>,
    events: usize,
}

struct Snapshot {
    state: State,
    denials: usize,
}

impl Harness {
    async fn new() -> Self {
        Self::over(FakeWorld::new()).await
    }

    async fn over(world: FakeWorld) -> Self {
        provision_keys(&world).await;
        world.personal_drive("alice").await;
        let authenticator = Arc::new(FakeCredentialAuthenticator::default());
        let settings = S3Settings {
            region: REGION.into(),
            ..S3Settings::default()
        };
        let gateway = S3Gateway::new(
            Arc::new(TenantRouter::single(world.services.clone())),
            authenticator.clone(),
            settings,
        );
        let mut h = Self {
            world,
            app: router(gateway),
            authenticator,
            fixture: Fixture {
                folder: NodeId::from_uuid(uuid::Uuid::nil()),
                uploads: Default::default(),
            },
        };
        h.fixture = h.seed().await;
        h
    }

    async fn seed(&self) -> Fixture {
        let full = self.issue(CredentialScope::UNRESTRICTED, 1);
        let mut uploads: [(String, String); 2] = Default::default();
        for (slot, place) in [Place::In, Place::Out].into_iter().enumerate() {
            // Tagged and with user metadata, so a refused tagging call that changed the
            // documents would show in the snapshot.
            let put = Call::new("PUT", &object(place), "")
                .header("x-amz-meta-color", "blue")
                .body(place.dir().as_bytes());
            assert_eq!(self.send(&put, &full).await.status, 200);
            let tags = "<Tagging><TagSet><Tag><Key>seed</Key><Value>1</Value></Tag></TagSet>\
                        </Tagging>";
            let tag = Call::new("PUT", &object(place), "tagging=").body(tags.as_bytes());
            assert_eq!(self.send(&tag, &full).await.status, 200);
            let create = Call::new("POST", &upload_path(place), "uploads=");
            let created = self.send(&create, &full).await;
            let id = element(&created.body, "UploadId");
            let part = Call::new(
                "PUT",
                &upload_path(place),
                &format!("partNumber=1&uploadId={id}"),
            )
            .body(b"part one");
            let etag = self.send(&part, &full).await.etag.expect("a part ETag");
            uploads[slot] = (id, etag);
        }
        let state = self.world.uow.state().await;
        let folder = state
            .tree
            .nodes
            .values()
            .find(|n| n.name.as_str() == "in")
            .expect("folder in")
            .id;
        Fixture { folder, uploads }
    }

    fn key(&self, scope: KeyScope) -> Key {
        let scope = CredentialScope {
            read_only: scope.read_only,
            root: scope.folder.then_some(self.fixture.folder),
        };
        self.issue(scope, 2)
    }

    fn issue(&self, scope: CredentialScope, seed: u8) -> Key {
        self.issue_for("alice", scope, seed)
    }

    fn issue_for(&self, subject: &str, scope: CredentialScope, seed: u8) -> Key {
        let mut principal = self.world.principal(subject, scope);
        principal.key_id = KeyId::generate(&[seed; KeyId::RANDOM_BYTES]);
        let secret = CredentialSecret::s3(&[seed; CredentialSecret::S3_BYTES]);
        let key = Key {
            id: principal.key_id.as_str().to_owned(),
            secret: secret.expose().to_owned(),
        };
        self.authenticator.issue(principal, secret);
        key
    }

    /// The bucket alias `name` for the folder `in`.
    async fn alias(&self, name: &str) {
        let alias = BucketAlias {
            tenant: self.world.tenant(),
            name: DriveSlug::parse(name).unwrap(),
            node: self.fixture.folder,
            created_by: SubjectId::new("root"),
            created_at: self.world.clock.now(),
        };
        let mut tx = self.world.uow.begin().await.unwrap();
        assert!(tx.bucket_aliases().insert(&alias).await.unwrap());
        tx.commit().await.unwrap();
    }

    async fn snapshot(&self) -> Snapshot {
        let s = self.world.uow.state().await;
        let denied = |kind: &EventKind| *kind == EventKind::AuthzDenied;
        let events = s.events.events.iter().filter(|e| !denied(&e.kind)).count();
        let denials = s.events.events.len() - events;
        let mut parts: Vec<String> = s
            .s3_multipart
            .parts
            .values()
            .map(|p| format!("{p:?}"))
            .collect();
        parts.sort();
        let mut metadata: Vec<String> =
            s.metadata.docs.values().map(|d| format!("{d:?}")).collect();
        metadata.sort();
        Snapshot {
            state: State {
                nodes: s.tree.nodes.values().cloned().collect(),
                versions: s.versions.versions.len(),
                metadata,
                uploads: s.s3_multipart.uploads.len(),
                parts,
                events,
            },
            denials,
        }
    }

    async fn send(&self, call: &Call, key: &Key) -> Answer {
        let res: Response<Body> = self.app.clone().oneshot(call.signed(key)).await.unwrap();
        let status = res.status().as_u16();
        let etag = res
            .headers()
            .get("etag")
            .map(|v| v.to_str().unwrap().to_owned());
        let body = res.into_body().collect().await.unwrap().to_bytes();
        Answer {
            status,
            etag,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }
}

fn element(xml: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let start = xml.find(&open).unwrap_or_else(|| panic!("{tag} in {xml}")) + open.len();
    let end = xml[start..].find(&format!("</{tag}>")).unwrap() + start;
    xml[start..end].to_owned()
}

// ---------------------------------------------------------------------------------------------
// Requests, signed with AWS Signature Version 4 (header form, signed payload).

struct Key {
    id: String,
    secret: String,
}

struct Answer {
    status: u16,
    etag: Option<String>,
    body: String,
}

/// A request; `query` is canonical already (sorted, encoded).
struct Call {
    method: &'static str,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Call {
    fn new(method: &'static str, path: &str, query: &str) -> Self {
        Self {
            method,
            path: path.to_owned(),
            query: query.to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn get(path: &str, query: &str) -> Self {
        Self::new("GET", path, query)
    }

    fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    fn body(mut self, body: &[u8]) -> Self {
        self.body = body.to_vec();
        self
    }

    fn signed(&self, key: &Key) -> Request<Body> {
        let now = time::OffsetDateTime::now_utc();
        let date = format!(
            "{:04}{:02}{:02}",
            now.year(),
            u8::from(now.month()),
            now.day()
        );
        let stamp = format!(
            "{date}T{:02}{:02}{:02}Z",
            now.hour(),
            now.minute(),
            now.second()
        );
        let payload = hex(&Sha256::digest(&self.body));
        let mut headers: BTreeMap<String, String> = self.headers.iter().cloned().collect();
        headers.insert("host".into(), HOST.into());
        headers.insert("x-amz-content-sha256".into(), payload.clone());
        headers.insert("x-amz-date".into(), stamp.clone());
        let canonical_headers = headers.iter().fold(String::new(), |mut out, (k, v)| {
            let _ = writeln!(out, "{k}:{v}");
            out
        });
        let names = headers.keys().cloned().collect::<Vec<_>>().join(";");
        let canonical = format!(
            "{}\n{}\n{}\n{canonical_headers}\n{names}\n{payload}",
            self.method, self.path, self.query
        );
        let scope = format!("{date}/{REGION}/s3/aws4_request");
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex(&Sha256::digest(canonical.as_bytes()))
        );
        let mut signing = format!("AWS4{}", key.secret).into_bytes();
        for part in [date.as_str(), REGION, "s3", "aws4_request"] {
            signing = hmac(&signing, part);
        }
        let signature = hex(&hmac(&signing, &to_sign));
        let uri = if self.query.is_empty() {
            self.path.clone()
        } else {
            format!("{}?{}", self.path, self.query)
        };
        let mut req = Request::builder().method(self.method).uri(uri);
        for (name, value) in &headers {
            req = req.header(name, value);
        }
        req.header("content-length", self.body.len())
            .header(
                "authorization",
                format!(
                    "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={signature}",
                    key.id
                ),
            )
            .body(Body::from(self.body.clone()))
            .unwrap()
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(data.as_bytes());
    mac.finalize().into_bytes().to_vec()
}
