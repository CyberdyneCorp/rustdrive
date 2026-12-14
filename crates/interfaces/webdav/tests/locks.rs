//! WebDAV locks across nodes (task 3.4, decision C14 of D-4a.6, webdav-api spec): two
//! in-process nodes over one store, a lock taken through node 1's lock system enforced on
//! node 2's endpoint, expiry, UNLOCK by another user `403`, and the statuses for locks a caller
//! may not take. A write that passes the lock check reaches the filesystem and replaces the file
//! (`204`); one that does not is `423` before it.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::header::AUTHORIZATION;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use dav_server::davpath::DavPath;
use rustdrive_application::credentials::{CredentialScope, Principal};
use rustdrive_application::fakes::{FakeCredentialAuthenticator, FakeWorld};
use rustdrive_application::ports::{Clock, IdGen};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::uow::UnitOfWork;
use rustdrive_application::usecases::upload::testing::provision_keys;
use rustdrive_domain::{
    CredentialSecret, DriveRole, NewNode, Node, NodeId, NodeKind, NodeName, SubjectId,
};
use rustdrive_webdav::locks::RequestLocks;
use rustdrive_webdav::{DavGateway, DavSettings, router};
use tower::ServiceExt;

const FILE: &str = "/dav/team/a.txt";

/// One store (the fake world) behind two nodes, each with its own gateway and credential
/// cache. Alice organizes the shared drive `team` holding `a.txt`, Bob is a member, and Carol
/// has a read-only app password for it.
struct Cluster {
    world: FakeWorld,
    nodes: [DavGateway; 2],
    principals: Vec<Principal>,
    passwords: Vec<String>,
}

const ALICE: usize = 0;
const BOB: usize = 1;
const CAROL: usize = 2;

async fn cluster() -> Cluster {
    let world = FakeWorld::new();
    let (drive, root) = world.shared_drive("team", "alice").await;
    for member in ["bob", "carol"] {
        world.add_member(drive.id, member, DriveRole::Member).await;
    }
    add_file(&world, &root, "a.txt").await;
    provision_keys(&world).await;
    let principals = vec![
        world.principal("alice", CredentialScope::UNRESTRICTED),
        world.principal("bob", CredentialScope::UNRESTRICTED),
        world.principal(
            "carol",
            CredentialScope {
                read_only: true,
                root: None,
            },
        ),
    ];
    let passwords: Vec<CredentialSecret> = (0..principals.len())
        .map(|i| CredentialSecret::app_password(&[7 + u8::try_from(i).unwrap(); 20]))
        .collect();
    let gateway = || {
        let authenticator = Arc::new(FakeCredentialAuthenticator::default());
        for (p, secret) in principals.iter().zip(&passwords) {
            authenticator.issue(p.clone(), secret.clone());
        }
        let settings = DavSettings {
            allow_insecure_http: true,
            max_lock_seconds: 3600,
            safe_save_window_seconds: 30,
        };
        DavGateway::new(
            Arc::new(TenantRouter::single(world.services.clone())),
            authenticator,
            settings,
        )
    };
    let nodes = [gateway(), gateway()];
    let passwords = principals
        .iter()
        .zip(&passwords)
        .map(|(p, s)| STANDARD.encode(format!("{}:{}", p.key_id.as_str(), s.expose())))
        .collect();
    Cluster {
        world,
        nodes,
        principals,
        passwords,
    }
}

async fn add_file(world: &FakeWorld, parent: &Node, name: &str) -> Node {
    let new = NewNode {
        id: NodeId::from_uuid(world.ids.next()),
        kind: NodeKind::File,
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

fn dav_path(uri: &str) -> DavPath {
    let mut path = DavPath::new(uri).unwrap();
    path.set_prefix("/dav").unwrap();
    path
}

impl Cluster {
    /// The lock system node `node` gives `who`'s request.
    fn locks(&self, node: usize, who: usize) -> RequestLocks {
        let services = Arc::new(self.world.services.clone());
        RequestLocks::new(&self.nodes[node], services, &self.principals[who])
    }

    /// Takes a lock as dav-server's LOCK handler does on `node`; returns its token.
    async fn lock(&self, node: usize, who: usize, uri: &str, shared: bool) -> Option<String> {
        let system = self.locks(node, who).system();
        let timeout = Some(Duration::from_secs(60));
        let taken = system
            .lock(&dav_path(uri), None, None, timeout, shared, false)
            .await;
        taken.ok().map(|l| l.token)
    }

    async fn send(
        &self,
        node: usize,
        who: usize,
        method: &str,
        headers: &[(&str, String)],
        body: &str,
    ) -> StatusCode {
        let mut req = Request::builder()
            .method(method)
            .uri(FILE)
            .header(AUTHORIZATION, format!("Basic {}", self.passwords[who]));
        for (name, value) in headers {
            req = req.header(*name, value);
        }
        let req = req.body(Body::from(body.to_owned())).unwrap();
        let app = router(self.nodes[node].clone());
        app.oneshot(req).await.unwrap().status()
    }

    async fn put(&self, node: usize, who: usize, token: Option<&str>) -> StatusCode {
        let headers: Vec<(&str, String)> = token
            .map(|t| vec![("If", format!("(<{t}>)"))])
            .unwrap_or_default();
        self.send(node, who, "PUT", &headers, "new").await
    }

    async fn unlock(&self, node: usize, who: usize, token: &str) -> StatusCode {
        let headers = [("Lock-Token", format!("<{token}>"))];
        self.send(node, who, "UNLOCK", &headers, "").await
    }

    async fn locks_held(&self) -> usize {
        self.world.uow.state().await.dav_locks.locks.len()
    }
}

const LOCKINFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:lockinfo xmlns:D="DAV:"><D:lockscope><D:exclusive/></D:lockscope><D:locktype><D:write/></D:locktype><D:owner>litmus</D:owner></D:lockinfo>"#;

#[tokio::test]
async fn a_lock_taken_on_node_1_is_423_on_node_2() {
    let c = cluster().await;
    let token = c.lock(0, ALICE, FILE, false).await.unwrap();
    assert_eq!(c.put(1, BOB, None).await, StatusCode::LOCKED);
    assert_eq!(c.put(1, ALICE, None).await, StatusCode::LOCKED, "no token");
    assert_eq!(
        c.put(1, BOB, Some(&token)).await,
        StatusCode::LOCKED,
        "another user's token"
    );
    assert_eq!(
        c.put(1, ALICE, Some(&token)).await,
        StatusCode::NO_CONTENT,
        "the owner with the token writes the file"
    );
    assert!(c.lock(1, BOB, FILE, false).await.is_none(), "a second lock");
}

#[tokio::test]
async fn an_expired_lock_stops_blocking() {
    let c = cluster().await;
    c.lock(0, ALICE, FILE, false).await.unwrap();
    assert_eq!(c.put(1, BOB, None).await, StatusCode::LOCKED);
    c.world.clock.advance(Duration::from_secs(61));
    assert_eq!(c.put(1, BOB, None).await, StatusCode::NO_CONTENT);
    assert!(c.lock(1, BOB, FILE, false).await.is_some());
}

#[tokio::test]
async fn a_stale_token_in_an_if_header_fails_the_precondition() {
    let c = cluster().await;
    let token = c.lock(0, ALICE, FILE, false).await.unwrap();
    assert_eq!(c.unlock(1, ALICE, &token).await, StatusCode::NO_CONTENT);
    assert_eq!(
        c.put(1, ALICE, Some(&token)).await,
        StatusCode::PRECONDITION_FAILED
    );
}

#[tokio::test]
async fn unlock_by_another_user_is_403_and_the_lock_stays() {
    let c = cluster().await;
    let token = c.lock(0, ALICE, FILE, false).await.unwrap();
    assert_eq!(c.unlock(1, BOB, &token).await, StatusCode::FORBIDDEN);
    assert_eq!(c.locks_held().await, 1);
    let guessed = "urn:uuid:00000000-0000-0000-0000-000000000001";
    assert_eq!(c.unlock(1, ALICE, guessed).await, StatusCode::CONFLICT);
    assert_eq!(c.unlock(1, ALICE, &token).await, StatusCode::NO_CONTENT);
    assert_eq!(c.locks_held().await, 0);
}

#[tokio::test]
async fn shared_locks_from_two_nodes_coexist() {
    let c = cluster().await;
    let first = c.lock(0, ALICE, FILE, true).await.unwrap();
    let second = c.lock(1, BOB, FILE, true).await.unwrap();
    assert_ne!(first, second);
    let system = c.locks(1, CAROL).system();
    assert_eq!(system.discover(&dav_path(FILE)).await.len(), 2);
    // Decision C14, as in the write use cases: no one writes while someone else holds a lock
    // on the resource, shared or not.
    assert_eq!(c.put(0, BOB, Some(&second)).await, StatusCode::LOCKED);
    assert_eq!(c.put(0, ALICE, Some(&first)).await, StatusCode::LOCKED);
    assert_eq!(c.unlock(0, ALICE, &first).await, StatusCode::NO_CONTENT);
    assert_eq!(
        c.put(0, BOB, Some(&second)).await,
        StatusCode::NO_CONTENT,
        "the last holder with its token writes the file"
    );
}

impl Cluster {
    /// A LOCK request to `uri` on node 0, with `headers`.
    async fn lock_request(&self, who: usize, uri: &str, headers: &[(&str, String)]) -> StatusCode {
        let mut req = Request::builder()
            .method("LOCK")
            .uri(uri)
            .header(AUTHORIZATION, format!("Basic {}", self.passwords[who]));
        for (name, value) in headers {
            req = req.header(*name, value);
        }
        let req = req.body(Body::from(LOCKINFO)).unwrap();
        let app = router(self.nodes[0].clone());
        app.oneshot(req).await.unwrap().status()
    }

    /// The names of the live nodes in the drive.
    async fn names(&self) -> Vec<String> {
        let state = self.world.uow.state().await;
        let mut names: Vec<String> = state
            .tree
            .nodes
            .values()
            .filter(|n| !n.is_trashed())
            .map(|n| n.name.as_str().to_owned())
            .collect();
        names.sort();
        names
    }
}

#[tokio::test]
async fn a_lock_on_an_unmapped_url_needs_the_folders_token() {
    let c = cluster().await;
    provision_keys(&c.world).await;
    let before = c.names().await;
    let folder = c.lock(0, ALICE, "/dav/team/", false).await.unwrap();
    let new = "/dav/team/new.txt";
    assert_eq!(
        c.lock_request(ALICE, new, &[]).await,
        StatusCode::LOCKED,
        "the folder's owner without its token"
    );
    assert_eq!(c.names().await, before, "no file is created");
    let held = [("If", format!("(<{folder}>)"))];
    assert_eq!(
        c.lock_request(ALICE, new, &held).await,
        StatusCode::CREATED,
        "with the folder's token the lock is taken on a new, empty file"
    );
    let mut after = before.clone();
    after.push("new.txt".to_owned());
    after.sort();
    assert_eq!(c.names().await, after, "the lock-null URL became a file");
    assert_eq!(
        c.locks_held().await,
        2,
        "the folder's lock and the new file's"
    );
}

#[tokio::test]
async fn lock_null_urls_ending_in_a_slash_or_under_a_missing_folder_are_409() {
    let c = cluster().await;
    provision_keys(&c.world).await;
    let before = c.names().await;
    for uri in ["/dav/team/new/", "/dav/team/missing/new.txt"] {
        assert_eq!(
            c.lock_request(ALICE, uri, &[]).await,
            StatusCode::CONFLICT,
            "{uri}"
        );
    }
    assert_eq!(c.names().await, before);
    assert_eq!(c.locks_held().await, 0);
}

#[tokio::test]
async fn locks_a_caller_may_not_take_are_refused_with_their_status() {
    let c = cluster().await;
    let lock = |who, uri: &'static str| {
        let c = &c;
        async move {
            let req = Request::builder()
                .method("LOCK")
                .uri(uri)
                .header(AUTHORIZATION, format!("Basic {}", c.passwords[who]))
                .body(Body::from(LOCKINFO))
                .unwrap();
            router(c.nodes[0].clone())
                .oneshot(req)
                .await
                .unwrap()
                .status()
        }
    };
    assert_eq!(lock(CAROL, FILE).await, StatusCode::FORBIDDEN, "read-only");
    assert_eq!(lock(ALICE, "/dav/").await, StatusCode::FORBIDDEN, "buckets");
    assert_eq!(
        lock(ALICE, "/dav/nothing/a.txt").await,
        StatusCode::NOT_FOUND,
        "an unknown bucket"
    );
    assert_eq!(c.locks_held().await, 0);
}
