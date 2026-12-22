//! Task 3.1: mounting `/dav/`, authentication, TLS, and what a caller may see.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod common;

use axum::http::StatusCode;
use axum::http::header::WWW_AUTHENTICATE;
use common::{Dav, empty, from_peer, propfind};
use rustdrive_application::credentials::CredentialScope;
use rustdrive_application::fakes::{FakeWorld, TestAuthz};
use rustdrive_application::usecases::ai::testing as ai;
use rustdrive_application::usecases::thumbnails::testing::{make_thumbnail, seed_photo};
use rustdrive_application::usecases::upload::testing::upload_bytes;
use rustdrive_domain::{EventKind, Node};

const ALL: CredentialScope = CredentialScope::UNRESTRICTED;

#[tokio::test]
async fn propfind_on_the_root_lists_the_drives_the_user_can_read() {
    let dav = Dav::new().await;
    dav.world.personal_drive("alice").await;
    dav.world.personal_drive("bob").await;
    dav.world.shared_drive("Team Docs", "alice").await;
    dav.world.shared_drive("Finance", "bob").await;
    let alice = dav.login("alice", ALL);

    let res = dav.send(propfind("/dav/", &alice, "1")).await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS, "{}", res.text());
    assert_eq!(
        res.hrefs(),
        ["/dav/", "/dav/personal/", "/dav/team-docs/"],
        "bob's personal drive and the unreadable Finance drive are not listed"
    );
}

#[tokio::test]
async fn a_folder_lists_its_live_children() {
    let dav = Dav::new().await;
    let (_, root) = dav.world.personal_drive("alice").await;
    let ctx = dav.world.ctx("alice");
    upload_bytes(&dav.world, &ctx, root.id, "notes.md", b"hello").await;
    upload_bytes(&dav.world, &ctx, root.id, "old.txt", b"bye").await;
    let alice = dav.login("alice", ALL);
    let res = dav
        .send(empty("DELETE", "/dav/personal/old.txt", &alice))
        .await;
    assert_eq!(res.status, StatusCode::NO_CONTENT);

    let res = dav.send(propfind("/dav/personal/", &alice, "1")).await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS);
    assert_eq!(res.hrefs(), ["/dav/personal/", "/dav/personal/notes.md"]);
    assert!(
        res.text()
            .contains("<D:getcontentlength>5</D:getcontentlength>")
    );
}

#[tokio::test]
async fn a_folder_scoped_password_sees_its_folder_as_root() {
    let dav = Dav::new().await;
    let (_, root) = dav.world.personal_drive("alice").await;
    let ctx = dav.world.ctx("alice");
    let projects = folder(&dav, &root, "Projects").await;
    upload_bytes(&dav.world, &ctx, projects.id, "plan.md", b"plan").await;
    upload_bytes(&dav.world, &ctx, root.id, "outside.md", b"no").await;
    let scope = CredentialScope {
        read_only: false,
        root: Some(projects.id),
    };
    let scoped = dav.login("alice", scope);

    let res = dav.send(propfind("/dav/", &scoped, "1")).await;
    assert_eq!(res.status, StatusCode::MULTI_STATUS, "{}", res.text());
    assert_eq!(res.hrefs(), ["/dav/", "/dav/plan.md"]);
    let res = dav.send(empty("GET", "/dav/plan.md", &scoped)).await;
    assert_eq!(res.body.as_ref(), b"plan");
    let res = dav
        .send(empty("GET", "/dav/personal/outside.md", &scoped))
        .await;
    assert_eq!(
        res.status,
        StatusCode::NOT_FOUND,
        "nothing outside the folder"
    );
    for attempt in [
        empty("DELETE", "/dav/", &scoped),
        common::transfer("MOVE", "/dav/", "/dav/elsewhere", &scoped),
    ] {
        let what = attempt.method().clone();
        let res = dav.send(attempt).await;
        assert_eq!(res.status, StatusCode::FORBIDDEN, "{what}: {}", res.text());
    }
    assert!(!dav.get_node(projects.id).await.is_trashed());
}

async fn folder(dav: &Dav, parent: &Node, name: &str) -> Node {
    let alice = dav.login_with_key("alice", ALL, 99);
    let uri = format!("/dav/personal/{name}");
    assert_eq!(
        parent.parent, None,
        "folders are made in the personal drive's root"
    );
    let res = dav.send(empty("MKCOL", &uri, &alice)).await;
    assert_eq!(res.status, StatusCode::CREATED);
    dav.node(name).await
}

#[tokio::test]
async fn missing_wrong_or_revoked_credentials_get_a_basic_challenge() {
    let dav = Dav::new().await;
    dav.world.personal_drive("alice").await;
    let alice = dav.login("alice", ALL);
    let principal = dav.world.principal("alice", ALL);
    let wrong = {
        let (scheme, _) = alice.split_once(' ').unwrap();
        format!(
            "{scheme} {}",
            base64_of(&format!("{}:nope", principal.key_id.as_str()))
        )
    };
    let res = dav.send(empty("PROPFIND", "/dav/", &wrong)).await;
    assert_unauthorized(&res);
    let res = dav
        .send(
            axum::http::Request::builder()
                .method("PROPFIND")
                .uri("/dav/")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await;
    assert_unauthorized(&res);

    assert_eq!(
        dav.send(propfind("/dav/", &alice, "0")).await.status,
        StatusCode::MULTI_STATUS
    );
    dav.auth.revoke(&principal.key_id);
    assert_unauthorized(&dav.send(propfind("/dav/", &alice, "0")).await);
}

fn base64_of(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}

fn assert_unauthorized(res: &common::Reply) {
    assert_eq!(res.status, StatusCode::UNAUTHORIZED);
    let challenge = res.headers[WWW_AUTHENTICATE].to_str().unwrap();
    assert!(challenge.starts_with("Basic "), "{challenge}");
}

#[tokio::test]
async fn production_mode_refuses_plain_http_before_reading_credentials() {
    let dav = Dav::production().await;
    dav.world.personal_drive("alice").await;
    let alice = dav.login("alice", ALL);

    let direct = from_peer(propfind("/dav/", &alice, "0"), "203.0.113.9");
    assert_eq!(dav.send(direct).await.status, StatusCode::FORBIDDEN);
    let mut forged = from_peer(propfind("/dav/", &alice, "0"), "203.0.113.9");
    forged
        .headers_mut()
        .insert("x-forwarded-proto", "https".parse().unwrap());
    assert_eq!(dav.send(forged).await.status, StatusCode::FORBIDDEN);
    let no_auth = from_peer(empty("PROPFIND", "/dav/", ""), "203.0.113.9");
    assert_eq!(
        dav.send(no_auth).await.status,
        StatusCode::FORBIDDEN,
        "refused before credentials are asked for"
    );

    let mut proxied = from_peer(propfind("/dav/", &alice, "0"), "10.0.0.5");
    proxied
        .headers_mut()
        .insert("x-forwarded-proto", "https".parse().unwrap());
    assert_eq!(dav.send(proxied).await.status, StatusCode::MULTI_STATUS);
}

#[tokio::test]
async fn unreadable_nodes_are_404_and_recorded() {
    let dav = Dav::new().await;
    dav.world.personal_drive("bob").await;
    let (_, team) = dav.world.shared_drive("Finance", "alice").await;
    let ctx = dav.world.ctx("alice");
    upload_bytes(&dav.world, &ctx, team.id, "salaries.csv", b"secret").await;
    let bob = dav.login("bob", ALL);
    let denials = dav.events(EventKind::AuthzDenied).await;

    for (method, uri) in [
        ("GET", "/dav/finance/salaries.csv"),
        ("PROPFIND", "/dav/finance/"),
        ("DELETE", "/dav/finance/salaries.csv"),
    ] {
        let res = dav.send(empty(method, uri, &bob)).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{method} {uri}");
    }
    assert!(dav.events(EventKind::AuthzDenied).await > denials);
    assert_eq!(dav.nodes("salaries.csv").await.len(), 1, "nothing changed");
}

#[tokio::test]
async fn an_undetermined_graph_answer_is_503_never_a_denial() {
    let dav = Dav::with(FakeWorld::with_authz(TestAuthz::Rebac), |_| {}).await;
    let (_, root) = dav.world.personal_drive("alice").await;
    let ctx = dav.world.ctx("alice");
    upload_bytes(&dav.world, &ctx, root.id, "a.txt", b"a").await;
    let alice = dav.login("alice", ALL);
    dav.world.graph.set_unavailable(true);

    for (method, uri) in [
        ("PROPFIND", "/dav/"),
        ("PROPFIND", "/dav/personal/"),
        ("GET", "/dav/personal/a.txt"),
        ("DELETE", "/dav/personal/a.txt"),
    ] {
        let res = dav.send(empty(method, uri, &alice)).await;
        assert_eq!(
            res.status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{method} {uri}: {}",
            res.text()
        );
    }
    assert_eq!(dav.nodes("a.txt").await.len(), 1, "nothing was trashed");
}

/// Thumbnails are not files (thumbnails TH14, task 4.3): making one leaves a folder's listing
/// as it was.
#[tokio::test]
async fn thumbnails_leave_listings_unchanged() {
    let dav = Dav::new().await;
    let (_, root) = dav.world.personal_drive("alice").await;
    let ctx = dav.world.ctx("alice");
    upload_bytes(&dav.world, &ctx, root.id, "notes.md", b"hello").await;
    let photo = seed_photo(&dav.world, &root, "photo.png").await;
    let alice = dav.login("alice", ALL);
    let before = dav.send(propfind("/dav/personal/", &alice, "1")).await;
    assert_eq!(before.status, StatusCode::MULTI_STATUS);
    assert_eq!(
        before.hrefs(),
        [
            "/dav/personal/",
            "/dav/personal/notes.md",
            "/dav/personal/photo.png"
        ]
    );

    make_thumbnail(&dav.world, &ctx, photo.node.id).await;
    let after = dav.send(propfind("/dav/personal/", &alice, "1")).await;
    assert_eq!(after.status, StatusCode::MULTI_STATUS);
    assert_eq!(after.text(), before.text());
}

/// Insights are no part of WebDAV (AI18, task 4.2): every property of a folder and of the file
/// is the same before and after they are made.
#[tokio::test]
async fn insights_show_nowhere() {
    let dav = Dav::with(FakeWorld::new(), ai::turn_on).await;
    let (_, root) = dav.world.personal_drive("alice").await;
    let s = &dav.world.services;
    ai::consent(s, &dav.world.admin_ctx("admin")).await;
    let ctx = dav.world.ctx("alice");
    let letter = upload_bytes(&dav.world, &ctx, root.id, "letter.txt", b"Dear Ann").await;
    let alice = dav.login("alice", ALL);
    let mut answers = Vec::new();
    for made in [false, true] {
        if made {
            ai::make_insights(s, &ctx, letter.node.id, "A SUMMARY").await;
        }
        for (path, depth) in [("/dav/personal/", "1"), ("/dav/personal/letter.txt", "0")] {
            let reply = dav.send(propfind(path, &alice, depth)).await;
            assert_eq!(reply.status, StatusCode::MULTI_STATUS);
            answers.push(reply.text());
        }
    }
    assert_eq!(answers[..2], answers[2..]);
    let all = answers.concat().to_lowercase();
    for leak in ["summary", "insight", "describe"] {
        assert!(!all.contains(leak), "{leak} in {all}");
    }
}
