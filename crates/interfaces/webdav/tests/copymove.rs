//! MOVE and COPY onto existing destinations, refusals that change nothing, and folder copies
//! in one step (task 3.2).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{Dav, empty, put, req, transfer};
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::fakes::{FakeWorld, TestAuthz};
use rustdrive_application::ports::Clock;
use rustdrive_application::usecases::tree::{self, UpdateNode};
use rustdrive_domain::{
    DavLock, EventKind, LockDepth, LockScope, LockToken, Node, NodeId, SubjectId,
};
use uuid::Uuid;

const ALL: CredentialScope = CredentialScope::UNRESTRICTED;

async fn alice() -> (Dav, String) {
    let dav = Dav::new().await;
    dav.world.personal_drive("alice").await;
    dav.world.shared_drive("Team Docs", "alice").await;
    let auth = dav.login("alice", ALL);
    (dav, auth)
}

async fn mkcol(dav: &Dav, uri: &str, auth: &str) {
    let res = dav.send(empty("MKCOL", uri, auth)).await;
    assert_eq!(res.status, StatusCode::CREATED, "MKCOL {uri}");
}

async fn create(dav: &Dav, uri: &str, auth: &str, data: &[u8]) {
    let res = dav.send(put(uri, auth, data)).await;
    assert_eq!(res.status, StatusCode::CREATED, "PUT {uri}");
}

/// The live node at `uri`'s last name below `parent`.
async fn child(dav: &Dav, parent: NodeId, name: &str) -> Option<Node> {
    dav.nodes(name)
        .await
        .into_iter()
        .find(|n| n.parent == Some(parent))
}

fn with_header(mut req: Request<Body>, name: &'static str, value: &'static str) -> Request<Body> {
    req.headers_mut().insert(name, value.parse().unwrap());
    req
}

async fn lock_by_bob(dav: &Dav, node: NodeId) {
    let lock = DavLock {
        tenant: dav.world.tenant(),
        token: LockToken::new(Uuid::from_u128(91)),
        node,
        owner: SubjectId::new("bob"),
        owner_info: None,
        scope: LockScope::Exclusive,
        depth: LockDepth::Zero,
        expires_at: dav.world.clock.now() + time::Duration::hours(1),
    };
    let key = (lock.tenant, lock.token.clone());
    let shared = dav.world.uow.shared_state();
    shared.lock().await.dav_locks.locks.insert(key, lock);
}

#[tokio::test]
async fn a_refused_move_or_copy_never_trashes_the_existing_destination() {
    let (dav, alice) = alice().await;
    create(&dav, "/dav/personal/a.txt", &alice, b"mine").await;
    create(&dav, "/dav/team-docs/a.txt", &alice, b"theirs").await;
    mkcol(&dav, "/dav/personal/dir", &alice).await;
    mkcol(&dav, "/dav/personal/dir/sub", &alice).await;
    let before = dav.world.uow.state().await.tree.nodes.clone();

    let refused = [
        ("MOVE", "/dav/personal/a.txt", "/dav/team-docs/a.txt"),
        ("COPY", "/dav/personal/a.txt", "/dav/team-docs/a.txt"),
        ("MOVE", "/dav/personal/dir", "/dav/personal/dir/sub"),
        ("COPY", "/dav/personal/dir", "/dav/personal/dir/sub"),
        ("MOVE", "/dav/personal/dir/sub", "/dav/personal/dir"),
        ("MOVE", "/dav/personal/a.txt", "/dav/personal/a.txt"),
    ];
    for (method, from, to) in refused {
        let res = dav.send(transfer(method, from, to, &alice)).await;
        assert_eq!(
            res.status,
            StatusCode::FORBIDDEN,
            "{method} {from} -> {to}: {}",
            res.text()
        );
    }
    assert_eq!(dav.world.uow.state().await.tree.nodes, before);
    assert_eq!(dav.events(EventKind::FileTrashed).await, 0);
    let res = dav.send(empty("GET", "/dav/team-docs/a.txt", &alice)).await;
    assert_eq!(res.body.as_ref(), b"theirs");
}

#[tokio::test]
async fn overwrite_f_onto_an_existing_destination_is_412() {
    let (dav, alice) = alice().await;
    create(&dav, "/dav/personal/a.txt", &alice, b"a").await;
    create(&dav, "/dav/personal/b.txt", &alice, b"b").await;
    let before = dav.world.uow.state().await.tree.nodes.clone();
    for method in ["MOVE", "COPY"] {
        let attempt = transfer(method, "/dav/personal/a.txt", "/dav/personal/b.txt", &alice);
        let res = dav.send(with_header(attempt, "overwrite", "F")).await;
        assert_eq!(res.status, StatusCode::PRECONDITION_FAILED, "{method}");
    }
    assert_eq!(dav.world.uow.state().await.tree.nodes, before);
}

#[tokio::test]
async fn a_move_onto_a_folder_trashes_it_in_one_entry_and_keeps_the_source_id() {
    let (dav, alice) = alice().await;
    mkcol(&dav, "/dav/personal/new", &alice).await;
    create(&dav, "/dav/personal/new/a.txt", &alice, b"new").await;
    mkcol(&dav, "/dav/personal/old", &alice).await;
    create(&dav, "/dav/personal/old/x.txt", &alice, b"x").await;
    create(&dav, "/dav/personal/old/y.txt", &alice, b"y").await;
    let source = dav.node("new").await;
    let old = dav.node("old").await;
    let x = dav.node("x.txt").await;

    let res = dav
        .send(transfer(
            "MOVE",
            "/dav/personal/new",
            "/dav/personal/old",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT, "{}", res.text());
    assert_eq!(dav.events(EventKind::FileTrashed).await, 1, "one entry");
    assert_eq!(dav.get_node(x.id).await.trash.map(|t| t.root), Some(old.id));
    let moved = dav.get_node(source.id).await;
    assert_eq!(moved.name.as_str(), "old");
    assert!(!moved.is_trashed());
    let res = dav
        .send(empty("GET", "/dav/personal/old/a.txt", &alice))
        .await;
    assert_eq!(res.body.as_ref(), b"new");
}

#[tokio::test]
async fn a_lock_on_the_source_is_423_before_the_destination_is_trashed() {
    let (dav, alice) = alice().await;
    create(&dav, "/dav/personal/a.txt", &alice, b"a").await;
    create(&dav, "/dav/personal/b.txt", &alice, b"b").await;
    lock_by_bob(&dav, dav.node("a.txt").await.id).await;

    let res = dav
        .send(transfer(
            "MOVE",
            "/dav/personal/a.txt",
            "/dav/personal/b.txt",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::LOCKED, "{}", res.text());
    assert_eq!(dav.nodes("b.txt").await.len(), 1, "b.txt is not trashed");
    assert_eq!(dav.events(EventKind::FileTrashed).await, 0);
}

#[tokio::test]
async fn an_unavailable_graph_is_503_and_trashes_nothing() {
    let dav = Dav::with(FakeWorld::with_authz(TestAuthz::Rebac), |_| {}).await;
    dav.world.personal_drive("alice").await;
    let alice = dav.login("alice", ALL);
    create(&dav, "/dav/personal/a.txt", &alice, b"a").await;
    create(&dav, "/dav/personal/b.txt", &alice, b"b").await;
    dav.world.graph.set_unavailable(true);

    for method in ["MOVE", "COPY"] {
        let attempt = transfer(method, "/dav/personal/a.txt", "/dav/personal/b.txt", &alice);
        let res = dav.send(attempt).await;
        assert_eq!(res.status, StatusCode::SERVICE_UNAVAILABLE, "{method}");
    }
    dav.world.graph.set_unavailable(false);
    assert_eq!(dav.nodes("b.txt").await.len(), 1);
    assert_eq!(dav.events(EventKind::FileTrashed).await, 0);
}

#[tokio::test]
async fn copying_a_confidential_folder_keeps_the_flag_in_one_step() {
    let (dav, alice) = alice().await;
    mkcol(&dav, "/dav/personal/secret", &alice).await;
    create(&dav, "/dav/personal/secret/a.txt", &alice, b"a").await;
    mkcol(&dav, "/dav/personal/secret/inner", &alice).await;
    let source = dav.node("secret").await;
    let mut cmd = UpdateNode::new(source.id);
    cmd.confidential = Some(true);
    let ctx = dav.world.ctx("alice");
    tree::update_node(&dav.world.services, &ctx, cmd, |_| Ok(()))
        .await
        .unwrap();
    let created = dav.events(EventKind::FileCreated).await;

    let res = dav
        .send(transfer(
            "COPY",
            "/dav/personal/secret",
            "/dav/personal/copy",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let copy = dav.node("copy").await;
    assert!(copy.confidential, "the copy stays confidential");
    assert_ne!(copy.id, source.id);
    assert!(child(&dav, copy.id, "a.txt").await.is_some());
    assert!(child(&dav, copy.id, "inner").await.is_some());
    assert_eq!(
        dav.events(EventKind::FileCreated).await,
        created + 1,
        "one copy_node step"
    );

    let shallow = with_header(
        transfer("COPY", "/dav/personal/secret", "/dav/personal/flat", &alice),
        "depth",
        "0",
    );
    let res = dav.send(shallow).await;
    assert_eq!(res.status, StatusCode::FORBIDDEN, "no unflagged copy");
    assert_eq!(dav.nodes("flat").await.len(), 0);
}

#[tokio::test]
async fn a_depth_0_copy_of_a_folder_makes_an_empty_folder() {
    let (dav, alice) = alice().await;
    mkcol(&dav, "/dav/personal/src", &alice).await;
    create(&dav, "/dav/personal/src/a.txt", &alice, b"a").await;
    let shallow = with_header(
        transfer("COPY", "/dav/personal/src", "/dav/personal/dst", &alice),
        "depth",
        "0",
    );
    let res = dav.send(shallow).await;
    assert_eq!(res.status, StatusCode::CREATED, "{}", res.text());
    let dst = dav.node("dst").await;
    assert!(child(&dav, dst.id, "a.txt").await.is_none());
}

#[tokio::test]
async fn a_copy_onto_an_existing_file_replaces_it() {
    let (dav, alice) = alice().await;
    create(&dav, "/dav/personal/a.txt", &alice, b"a").await;
    create(&dav, "/dav/personal/b.txt", &alice, b"b").await;
    let res = dav
        .send(transfer(
            "COPY",
            "/dav/personal/a.txt",
            "http://localhost/dav/personal/b.txt",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT, "{}", res.text());
    let res = dav.send(empty("GET", "/dav/personal/b.txt", &alice)).await;
    assert_eq!(res.body.as_ref(), b"a");
    assert_eq!(dav.events(EventKind::FileTrashed).await, 1);
}

#[tokio::test]
async fn a_missing_destination_parent_is_409_and_outside_dav_502() {
    let (dav, alice) = alice().await;
    create(&dav, "/dav/personal/a.txt", &alice, b"a").await;
    let res = dav
        .send(transfer(
            "MOVE",
            "/dav/personal/a.txt",
            "/dav/personal/no/such.txt",
            &alice,
        ))
        .await;
    assert_eq!(res.status, StatusCode::CONFLICT);
    let res = dav
        .send(transfer("MOVE", "/dav/personal/a.txt", "/v1/files", &alice))
        .await;
    assert_eq!(res.status, StatusCode::BAD_GATEWAY);
}

#[tokio::test]
async fn delete_with_a_malformed_depth_is_400_and_trashes_nothing() {
    let (dav, alice) = alice().await;
    mkcol(&dav, "/dav/personal/dir", &alice).await;
    let delete = req("DELETE", "/dav/personal/dir", &alice)
        .header("depth", "1")
        .body(Body::empty())
        .unwrap();
    let res = dav.send(delete).await;
    assert_eq!(res.status, StatusCode::BAD_REQUEST);
    assert_eq!(dav.nodes("dir").await.len(), 1);
    let delete = req("DELETE", "/dav/personal/dir", &alice)
        .header("depth", "infinity")
        .body(Body::empty())
        .unwrap();
    assert_eq!(dav.send(delete).await.status, StatusCode::NO_CONTENT);
}
