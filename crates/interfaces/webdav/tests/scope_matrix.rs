//! Task 2.8, the WebDAV side of the credential-scope denial matrix: every method that reads or
//! changes a resource is sent with an app password of each scope (none, read-only, folder
//! root, both) against a file inside and one outside the folder `in`, each cell on a fresh
//! world.
//!
//! A folder-scoped password sees its folder as `/dav/` (webdav-api spec, "Scoped app password
//! sees its folder as root"), so nothing outside it has a URL: the outside file's URL for an
//! unrestricted password, `/dav/personal/out/a.txt`, names a path below the folder, which
//! does not exist (`404`, or `409` where a write needs a missing parent). Those `Out` cells
//! check the namespace; confinement against dot segments in the Request-URI and in the
//! `Destination` header is checked by `a_folder_password_cannot_climb_out_with_dot_segments`.
//! A write through a
//! read-only password is `403` and audited. A refused cell changes nothing (no node, version,
//! property, lock or event other than the audit record). Runs against either authorization
//! fake (`RUSTDRIVE_TEST_AUTHZ=rebac`).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use axum::body::Body;
use axum::http::header::CONTENT_LENGTH;
use axum::http::{Request, StatusCode};
use common::{Dav, Reply, empty, propfind, put, req, transfer};
use rustdrive_application::credentials::CredentialScope;
use rustdrive_domain::{EventKind, NodeId};

#[derive(Debug, Clone, Copy)]
enum Place {
    In,
    Out,
}

/// A password's scope; a folder scope is rooted at `in`.
#[derive(Debug, Clone, Copy)]
struct PasswordScope {
    name: &'static str,
    read_only: bool,
    folder: bool,
}

const SCOPES: [PasswordScope; 4] = [
    PasswordScope {
        name: "none",
        read_only: false,
        folder: false,
    },
    PasswordScope {
        name: "read-only",
        read_only: true,
        folder: false,
    },
    PasswordScope {
        name: "folder",
        read_only: false,
        folder: true,
    },
    PasswordScope {
        name: "both",
        read_only: true,
        folder: true,
    },
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cell {
    Allowed,
    Denied,
    Hidden,
}

fn expected(scope: PasswordScope, place: Place, writes: bool) -> Cell {
    if scope.folder && matches!(place, Place::Out) {
        Cell::Hidden
    } else if scope.read_only && writes {
        Cell::Denied
    } else {
        Cell::Allowed
    }
}

/// The URL of the folder holding the cell's file, for a password of `scope`.
fn folder_url(scope: PasswordScope, place: Place) -> &'static str {
    match (scope.folder, place) {
        (true, Place::In) => "/dav",
        (false, Place::In) => "/dav/personal/in",
        (_, Place::Out) => "/dav/personal/out",
    }
}

/// One method of the matrix: its request below the folder URL, and its success status.
struct Op {
    name: &'static str,
    writes: bool,
    request: fn(&str, &str) -> Request<Body>,
    ok: u16,
    /// Text a success body holds.
    marker: Option<&'static str>,
}

const SET_COLOR: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propertyupdate xmlns:D="DAV:" xmlns:Z="urn:example"><D:set><D:prop><Z:color>red</Z:color></D:prop></D:set></D:propertyupdate>"#;

const LOCK_INFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner>matrix</D:owner></D:lockinfo>"#;

fn with_body(method: &str, uri: &str, auth: &str, body: &str) -> Request<Body> {
    req(method, uri, auth)
        .header("content-type", "application/xml")
        .header(CONTENT_LENGTH, body.len())
        .body(Body::from(body.to_owned()))
        .unwrap()
}

fn ops() -> Vec<Op> {
    let op = |name, writes, request, ok| Op {
        name,
        writes,
        request,
        ok,
        marker: None,
    };
    vec![
        Op {
            marker: Some("a.txt"),
            ..op(
                "PROPFIND (depth 1)",
                false,
                |dir, auth| propfind(&format!("{dir}/"), auth, "1"),
                207,
            )
        },
        op(
            "PROPFIND (depth 0)",
            false,
            |dir, auth| propfind(&format!("{dir}/a.txt"), auth, "0"),
            207,
        ),
        op(
            "GET",
            false,
            |dir, auth| empty("GET", &format!("{dir}/a.txt"), auth),
            200,
        ),
        op(
            "HEAD",
            false,
            |dir, auth| empty("HEAD", &format!("{dir}/a.txt"), auth),
            200,
        ),
        op(
            "PUT (new)",
            true,
            |dir, auth| put(&format!("{dir}/new.txt"), auth, b"new"),
            201,
        ),
        op(
            "PUT (new version)",
            true,
            |dir, auth| put(&format!("{dir}/a.txt"), auth, b"again"),
            204,
        ),
        op(
            "DELETE",
            true,
            |dir, auth| empty("DELETE", &format!("{dir}/a.txt"), auth),
            204,
        ),
        op(
            "MKCOL",
            true,
            |dir, auth| empty("MKCOL", &format!("{dir}/sub"), auth),
            201,
        ),
        op(
            "COPY",
            true,
            |dir, auth| {
                transfer(
                    "COPY",
                    &format!("{dir}/a.txt"),
                    &format!("{dir}/c.txt"),
                    auth,
                )
            },
            201,
        ),
        op(
            "MOVE",
            true,
            |dir, auth| {
                transfer(
                    "MOVE",
                    &format!("{dir}/a.txt"),
                    &format!("{dir}/m.txt"),
                    auth,
                )
            },
            201,
        ),
        op(
            "PROPPATCH",
            true,
            |dir, auth| with_body("PROPPATCH", &format!("{dir}/a.txt"), auth, SET_COLOR),
            207,
        ),
        op(
            "LOCK",
            true,
            |dir, auth| with_body("LOCK", &format!("{dir}/a.txt"), auth, LOCK_INFO),
            200,
        ),
    ]
}

#[tokio::test]
async fn every_method_honours_every_scope() {
    let mut failures = Vec::new();
    for op in ops() {
        for scope in SCOPES {
            for place in [Place::In, Place::Out] {
                if let Err(why) = cell(&op, scope, place).await {
                    failures.push(format!("{} × {} × {place:?}: {why}", op.name, scope.name));
                }
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// A folder-scoped password can neither delete nor move its own root (`/dav/` would leave its
/// namespace), whatever its own access to the folder.
#[tokio::test]
async fn a_folder_password_cannot_remove_its_root() {
    let world = World::new().await;
    let auth = world.password(SCOPES[2]);
    for request in [
        empty("DELETE", "/dav/", &auth),
        transfer("MOVE", "/dav/", "/dav/elsewhere", &auth),
    ] {
        let method = request.method().clone();
        let before = world.state().await;
        let res = world.dav.send(request).await;
        assert_eq!(
            res.status,
            StatusCode::FORBIDDEN,
            "{method}: {}",
            res.text()
        );
        assert_eq!(world.state().await, before, "{method} changed nothing");
    }
}

/// The paths that would climb from a folder password's root (`/dav/` = `personal/in`) to
/// `personal/out/a.txt`: raw, percent-encoded and mixed dot segments.
const CLIMBS: [&str; 6] = [
    "/dav/../out/a.txt",
    "/dav/%2e%2e/out/a.txt",
    "/dav/%2E%2E/out/a.txt",
    "/dav/.%2e/out/a.txt",
    "/dav/sub/../../out/a.txt",
    "/dav/%2e%2e%2fout%2fa.txt",
];

/// A folder-scoped password cannot leave its folder through dot segments, as the Request-URI
/// or as the `Destination` of a `COPY` or `MOVE` (absolute URL or path): `out/a.txt` keeps its
/// content and nothing is created or changed. A climbing Request-URI is a `4xx` (it was `502`
/// before the router refused it); a climbing `Destination` names another namespace, which RFC
/// 4918 (section 9.8.5) answers `502`.
#[tokio::test]
async fn a_folder_password_cannot_climb_out_with_dot_segments() {
    let world = World::new().await;
    let auth = world.password(SCOPES[2]);
    let mut attempts: Vec<(Request<Body>, &[u16])> = Vec::new();
    for climb in CLIMBS {
        for request in [
            empty("GET", climb, &auth),
            propfind(climb, &auth, "0"),
            put(climb, &auth, b"escaped"),
            empty("DELETE", climb, &auth),
            transfer("COPY", climb, "/dav/stolen.txt", &auth),
            transfer("MOVE", climb, "/dav/stolen.txt", &auth),
        ] {
            attempts.push((request, &[400, 403, 404]));
        }
        for destination in [climb.to_owned(), format!("http://dav.test{climb}")] {
            for method in ["COPY", "MOVE"] {
                let mut request = transfer(method, "/dav/a.txt", &destination, &auth);
                request
                    .headers_mut()
                    .insert("overwrite", "T".parse().unwrap());
                attempts.push((request, &[400, 403, 404, 502]));
            }
        }
    }
    let mut failures = Vec::new();
    for (request, wanted) in attempts {
        let label = format!(
            "{} {} -> {:?}",
            request.method(),
            request.uri(),
            request.headers().get("destination")
        );
        let before = world.state().await;
        let res = world.dav.send(request).await;
        if let Err(why) = status_in(&res, wanted) {
            failures.push(format!("{label}: {why}"));
        }
        if world.state().await != before {
            failures.push(format!("{label}: changed state"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
    let full = world
        .dav
        .login_with_key("alice", CredentialScope::UNRESTRICTED, 98);
    let out = world
        .dav
        .send(empty("GET", "/dav/personal/out/a.txt", &full))
        .await;
    assert_eq!(out.status, StatusCode::OK);
    assert_eq!(out.text(), "a");
}

async fn cell(op: &Op, scope: PasswordScope, place: Place) -> Result<(), String> {
    let world = World::new().await;
    let auth = world.password(scope);
    let before = world.state().await;
    let denials = world.dav.events(EventKind::AuthzDenied).await;
    let res = world
        .dav
        .send((op.request)(folder_url(scope, place), &auth))
        .await;
    let want = expected(scope, place, op.writes);
    match want {
        Cell::Allowed => check_allowed(op, &res),
        Cell::Denied => status_in(&res, &[403]),
        Cell::Hidden => status_in(&res, &[404, 409]),
    }?;
    if want == Cell::Allowed {
        return Ok(());
    }
    if world.state().await != before {
        return Err("a refused request changed state".into());
    }
    let audited = world.dav.events(EventKind::AuthzDenied).await > denials;
    if want == Cell::Denied && !audited {
        return Err("no authz.denied record".into());
    }
    Ok(())
}

fn check_allowed(op: &Op, res: &Reply) -> Result<(), String> {
    status_in(res, &[op.ok])?;
    match op.marker {
        Some(m) if !res.text().contains(m) => Err(format!("{m} missing in {}", res.text())),
        _ => Ok(()),
    }
}

fn status_in(res: &Reply, wanted: &[u16]) -> Result<(), String> {
    if wanted.contains(&res.status.as_u16()) {
        Ok(())
    } else {
        Err(format!(
            "status {} (wanted {wanted:?}): {}",
            res.status,
            res.text()
        ))
    }
}

/// Alice's personal drive with `in/a.txt` and `out/a.txt`, made with her unrestricted
/// password.
struct World {
    dav: Dav,
    folder: NodeId,
}

/// What a refused request must leave as it was.
#[derive(Debug, PartialEq)]
struct State {
    nodes: Vec<rustdrive_domain::Node>,
    versions: usize,
    metadata: usize,
    locks: usize,
    events: usize,
}

impl World {
    async fn new() -> Self {
        let dav = Dav::new().await;
        dav.world.personal_drive("alice").await;
        let full = dav.login_with_key("alice", CredentialScope::UNRESTRICTED, 99);
        for dir in ["in", "out"] {
            let res = dav
                .send(empty("MKCOL", &format!("/dav/personal/{dir}"), &full))
                .await;
            assert_eq!(res.status, StatusCode::CREATED);
            let res = dav
                .send(put(&format!("/dav/personal/{dir}/a.txt"), &full, b"a"))
                .await;
            assert_eq!(res.status, StatusCode::CREATED);
        }
        let folder = dav.node("in").await.id;
        Self { dav, folder }
    }

    fn password(&self, scope: PasswordScope) -> String {
        let scope = CredentialScope {
            read_only: scope.read_only,
            root: scope.folder.then_some(self.folder),
        };
        self.dav.login_with_key("alice", scope, 3)
    }

    async fn state(&self) -> State {
        let s = self.dav.world.uow.state().await;
        let events = s
            .events
            .events
            .iter()
            .filter(|e| e.kind != EventKind::AuthzDenied)
            .count();
        State {
            nodes: s.tree.nodes.values().cloned().collect(),
            versions: s.versions.versions.len(),
            metadata: s.metadata.docs.len(),
            locks: s.dav_locks.locks.len(),
            events,
        }
    }
}
