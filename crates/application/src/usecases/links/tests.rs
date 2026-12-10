use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::StreamExt;
use rustdrive_crypto::Token;
use rustdrive_domain::{Access, DriveRole, EventKind, LinkRole, Node, NodeId, Rate};
use uuid::Uuid;

use super::*;
use crate::error::{AppError, ErrorCode};
use crate::fakes::{FakeWorld, TestAuthz};
use crate::ports::BlobStore;
use crate::ports::Clock;
use crate::ports::page::PageRequest;
use crate::uow::UnitOfWork;
use crate::usecases::download::testing::seed_file;
use crate::usecases::tree::{CreateFolder, create_folder, trash_node};

const DAY: Duration = Duration::from_hours(24);

/// Alice's drive: `root/A/B/report.pdf` and `root/S/other.pdf`.
struct Tree {
    world: FakeWorld,
    root: Node,
    a: Node,
    b: Node,
    report: Node,
    sibling: Node,
    other: Node,
}

async fn tree_with(world: FakeWorld) -> Tree {
    let (_, root) = world.personal_drive("alice").await;
    let a = folder(&world, root.id, "A").await;
    let b = folder(&world, a.id, "B").await;
    let report = seed_file(&world, &b, "report.pdf", &[b"quarterly numbers"], 1024)
        .await
        .node;
    let sibling = folder(&world, root.id, "S").await;
    let other = seed_file(&world, &sibling, "other.pdf", &[b"not shared"], 1024)
        .await
        .node;
    Tree {
        world,
        root,
        a,
        b,
        report,
        sibling,
        other,
    }
}

async fn tree() -> Tree {
    tree_with(FakeWorld::new()).await
}

async fn folder(world: &FakeWorld, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.into(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
}

fn new_link(node: NodeId) -> CreateLink {
    CreateLink {
        node,
        role: LinkRole::View,
        expires_at: None,
        password: None,
        max_downloads: None,
    }
}

async fn create(world: &FakeWorld, cmd: CreateLink) -> CreatedLink {
    create_link(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
}

fn ip(n: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(203, 0, 113, n))
}

fn request(token: &str, node: Option<NodeId>) -> LinkRequest {
    LinkRequest {
        token: Token::decode(token).unwrap(),
        password: None,
        client_ip: Some(ip(1)),
        node,
        routed_to: None,
    }
}

fn with_password(mut req: LinkRequest, password: &str) -> LinkRequest {
    req.password = Some(password.into());
    req
}

fn unknown_token() -> String {
    Token::generate().unwrap().encode()
}

async fn open(world: &FakeWorld, req: &LinkRequest) -> Result<OpenedLink, AppError> {
    open_link(&world.services, req).await
}

async fn open_err(world: &FakeWorld, req: &LinkRequest) -> ErrorCode {
    open(world, req).await.unwrap_err().code()
}

async fn download_bytes(world: &FakeWorld, req: &LinkRequest) -> Result<Vec<u8>, AppError> {
    let mut body = download_through_link(&world.services, req)
        .await?
        .opened
        .body;
    let mut bytes = Vec::new();
    while let Some(chunk) = body.next().await {
        bytes.extend_from_slice(&chunk?);
    }
    Ok(bytes)
}

fn names(page: &crate::ports::page::Page<Node>) -> Vec<&str> {
    page.items.iter().map(|n| n.name.as_str()).collect()
}

// Creation (task 5.1).

#[tokio::test]
async fn a_link_stores_only_hashes_and_returns_its_token_once() {
    let t = tree().await;
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        max_downloads: Some(3),
        ..new_link(t.a.id)
    };
    let created = create(&t.world, cmd).await;

    assert_eq!(created.token.len(), 43);
    assert_eq!(created.url, format!("/s/{}", created.token));
    let state = t.world.uow.state().await;
    let stored = &state.share_links.links[&(t.world.tenant(), created.link.id)];
    let raw = Token::decode(&created.token).unwrap();
    assert_eq!(stored.token_hash.0, raw.hash(), "SHA-256 of the token");
    let phc = stored.password_hash.as_deref().unwrap();
    assert!(phc.starts_with("$argon2id$") && !phc.contains("hunter2"));
    assert_eq!(stored.max_downloads, Some(3));
    assert_eq!(stored.created_by.as_str(), "alice");
    assert!(!format!("{created:?}").contains(&created.token));

    let events = t.world.uow.events_of(EventKind::LinkCreated).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].node, Some(t.a.id));
    assert_eq!(events[0].payload["link_id"], created.link.id.to_string());
    assert_eq!(events[0].payload["role"], "view");
    assert_eq!(events[0].payload["has_password"], true);
    assert!(
        !serde_json::to_string(&events[0].payload)
            .unwrap()
            .contains(&created.token)
    );
}

#[tokio::test]
async fn link_urls_use_the_public_base_url() {
    let mut world = FakeWorld::new();
    world.services.settings.links.public_base_url = Some("https://drive.example/".into());
    let t = tree_with(world).await;
    let created = create(&t.world, new_link(t.a.id)).await;
    assert_eq!(
        created.url,
        format!("https://drive.example/s/{}", created.token)
    );
}

#[tokio::test]
async fn only_managers_create_list_and_revoke_links() {
    let world = FakeWorld::new();
    let (drive, root) = world.shared_drive("Team", "olga").await;
    world.authz.grant_drive("vic", drive.id, Access::Read);
    let s = &world.services;
    let link = create_link(s, &world.ctx("olga"), new_link(root.id))
        .await
        .unwrap();
    let page = PageRequest::first(10);

    let viewer = world.ctx("vic");
    let err = create_link(s, &viewer, new_link(root.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = list_links(s, &viewer, root.id, &page).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    let err = revoke_link(s, &viewer, link.link.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);

    let stranger = world.ctx("mallory");
    let err = create_link(s, &stranger, new_link(root.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let err = revoke_link(s, &stranger, link.link.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(world.uow.events_of(EventKind::LinkRevoked).await.len(), 0);
}

#[tokio::test]
async fn invalid_settings_are_refused() {
    let mut world = FakeWorld::new();
    world.services.settings.links.max_expiry = Some(7 * DAY);
    let t = tree_with(world).await;
    let now = t.world.clock.now();
    let ctx = t.world.ctx("alice");
    let s = &t.world.services;
    let cases = [
        CreateLink {
            expires_at: Some(now),
            ..new_link(t.a.id)
        },
        CreateLink {
            expires_at: Some(now + 8 * DAY),
            ..new_link(t.a.id)
        },
        CreateLink {
            password: Some(String::new()),
            ..new_link(t.a.id)
        },
        CreateLink {
            max_downloads: Some(0),
            ..new_link(t.a.id)
        },
    ];
    for cmd in cases {
        let label = format!("{cmd:?}");
        let err = create_link(s, &ctx, cmd).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{label}");
    }
    let capped = create(&t.world, new_link(t.a.id)).await;
    assert_eq!(capped.link.expires_at, Some(now + 7 * DAY), "the default");
}

#[tokio::test]
async fn a_trashed_node_gets_no_new_link() {
    let t = tree().await;
    trash_node(&t.world.services, &t.world.ctx("alice"), t.b.id)
        .await
        .unwrap();
    let err = create_link(&t.world.services, &t.world.ctx("alice"), new_link(t.b.id))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
}

// Resolution and subtree scoping (task 5.2).

#[tokio::test]
async fn a_folder_link_opens_its_folder_and_browses_inside() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;

    let opened = open(&t.world, &request(&link.token, None)).await.unwrap();
    assert_eq!(opened.node.id, t.a.id);
    let page = list_link_children(&t.world.services, &opened, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(names(&page), ["B"]);

    let inner = open(&t.world, &request(&link.token, Some(t.b.id)))
        .await
        .unwrap();
    let page = list_link_children(&t.world.services, &inner, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(names(&page), ["report.pdf"]);

    let file = open(&t.world, &request(&link.token, Some(t.report.id)))
        .await
        .unwrap();
    assert_eq!(file.node.name.as_str(), "report.pdf");
    let page = list_link_children(&t.world.services, &file, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items, []);
}

#[tokio::test]
async fn nodes_outside_the_link_are_not_found() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;
    let (_, bobs_root) = t.world.personal_drive("bob").await;
    let unknown = NodeId::from_uuid(Uuid::from_u128(0xDEAD));
    for outside in [t.root.id, t.sibling.id, t.other.id, bobs_root.id, unknown] {
        let req = request(&link.token, Some(outside));
        assert_eq!(open_err(&t.world, &req).await, ErrorCode::NotFound);
        let err = download_through_link(&t.world.services, &req)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound);
    }
}

#[tokio::test]
async fn a_file_link_reaches_that_file_only() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.report.id)).await;
    let bytes = download_bytes(&t.world, &request(&link.token, None))
        .await
        .unwrap();
    assert_eq!(bytes, b"quarterly numbers");
    let req = request(&link.token, Some(t.b.id));
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::NotFound);
}

#[tokio::test]
async fn an_unknown_token_is_not_found() {
    let t = tree().await;
    let req = request(&unknown_token(), None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::NotFound);
}

// Gone links, one test per rule (task 5.3).

#[tokio::test]
async fn an_expired_link_is_gone() {
    let t = tree().await;
    let cmd = CreateLink {
        expires_at: Some(t.world.clock.now() + DAY),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    open(&t.world, &request(&link.token, None)).await.unwrap();
    t.world.clock.advance(DAY);
    let req = request(&link.token, None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_revoked_link_is_gone() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;
    revoke_link(&t.world.services, &t.world.ctx("alice"), link.link.id)
        .await
        .unwrap();
    let req = request(&link.token, None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_link_out_of_downloads_is_gone() {
    let t = tree().await;
    let cmd = CreateLink {
        max_downloads: Some(2),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    let file = request(&link.token, Some(t.report.id));
    for _ in 0..2 {
        download_bytes(&t.world, &file).await.unwrap();
    }
    let err = download_bytes(&t.world, &file).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::LinkGone);
    let req = request(&link.token, None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::LinkGone);
    let state = t.world.uow.state().await;
    assert_eq!(
        state.share_links.links[&(t.world.tenant(), link.link.id)].downloads,
        2
    );
}

#[tokio::test]
async fn a_link_whose_creator_lost_manage_is_gone() {
    let world = FakeWorld::new();
    let (drive, root) = world.shared_drive("Team", "olga").await;
    world
        .add_member(drive.id, "carl", DriveRole::Organizer)
        .await;
    let link = create_link(&world.services, &world.ctx("carl"), new_link(root.id))
        .await
        .unwrap();
    open(&world, &request(&link.token, None)).await.unwrap();

    world.add_member(drive.id, "carl", DriveRole::Member).await;
    let req = request(&link.token, None);
    assert_eq!(open_err(&world, &req).await, ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_link_to_a_trashed_node_is_gone() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.b.id)).await;
    trash_node(&t.world.services, &t.world.ctx("alice"), t.a.id)
        .await
        .unwrap();
    let req = request(&link.token, None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::LinkGone);
}

#[tokio::test]
async fn a_trashed_node_inside_a_link_is_not_found() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;
    trash_node(&t.world.services, &t.world.ctx("alice"), t.b.id)
        .await
        .unwrap();
    let req = request(&link.token, Some(t.report.id));
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::NotFound);
    let opened = open(&t.world, &request(&link.token, None)).await.unwrap();
    let page = list_link_children(&t.world.services, &opened, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items, []);
}

#[tokio::test]
async fn the_creator_check_fails_closed_when_the_graph_is_down() {
    let t = tree_with(FakeWorld::with_authz(TestAuthz::Rebac)).await;
    let link = create(&t.world, new_link(t.a.id)).await;
    t.world.graph.set_unavailable(true);
    let req = request(&link.token, None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::Unavailable);
}

// Passwords, rate limits and timing (task 5.4).

#[tokio::test]
async fn a_password_link_needs_its_password() {
    let t = tree().await;
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    let req = request(&link.token, None);
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::PasswordRequired);
    let wrong = with_password(request(&link.token, None), "hunter3");
    assert_eq!(
        open_err(&t.world, &wrong).await,
        ErrorCode::PasswordRequired
    );
    let right = with_password(request(&link.token, Some(t.report.id)), "hunter2");
    assert_eq!(open(&t.world, &right).await.unwrap().node.id, t.report.id);
}

#[tokio::test]
async fn wrong_passwords_are_limited_per_link_and_client() {
    let t = tree().await;
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    let wrong = with_password(request(&link.token, None), "guess");
    for _ in 0..10 {
        assert_eq!(
            open_err(&t.world, &wrong).await,
            ErrorCode::PasswordRequired
        );
    }
    let right = with_password(request(&link.token, None), "hunter2");
    let err = open(&t.world, &right).await.unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::RateLimited,
        "even the right password"
    );
    assert!(err.retry_after().is_some_and(|d| d > Duration::ZERO));

    let mut elsewhere = with_password(request(&link.token, None), "hunter2");
    elsewhere.client_ip = Some(ip(2));
    open(&t.world, &elsewhere).await.unwrap();

    t.world.clock.advance(Duration::from_mins(1));
    open(&t.world, &right).await.unwrap();
}

#[tokio::test]
async fn failed_opens_are_limited_per_client() {
    let mut world = FakeWorld::new();
    world.services.settings.links.failed_opens = Rate::per_minute(3);
    let t = tree_with(world).await;
    let link = create(&t.world, new_link(t.a.id)).await;
    let unknown = request(&unknown_token(), None);
    for _ in 0..3 {
        assert_eq!(open_err(&t.world, &unknown).await, ErrorCode::NotFound);
    }
    assert_eq!(open_err(&t.world, &unknown).await, ErrorCode::RateLimited);
    let valid = request(&link.token, None);
    assert_eq!(
        open_err(&t.world, &valid).await,
        ErrorCode::RateLimited,
        "a blocked client opens nothing"
    );
    let mut elsewhere = request(&link.token, None);
    elsewhere.client_ip = Some(ip(9));
    open(&t.world, &elsewhere).await.unwrap();
}

/// Unknown tokens answer in the time a wrong password takes (both pay one Argon2id check),
/// so the time of a 404 says nothing. The bound is loose for noisy CI machines, and still far
/// below the gap without the dummy check (an unknown token would then answer in microseconds,
/// against tens of milliseconds for a wrong password).
#[tokio::test]
async fn unknown_tokens_take_as_long_as_wrong_passwords() {
    let t = tree().await;
    let cmd = CreateLink {
        password: Some("hunter2".into()),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    let mut unknown = Vec::new();
    let mut wrong = Vec::new();
    for n in 0..15u8 {
        let mut req = request(&unknown_token(), None);
        req.client_ip = Some(ip(n));
        unknown.push(timed(&t.world, &req, ErrorCode::NotFound).await);
        let mut req = with_password(request(&link.token, None), "guess");
        req.client_ip = Some(ip(n));
        wrong.push(timed(&t.world, &req, ErrorCode::PasswordRequired).await);
    }
    let (u, w) = (median(unknown), median(wrong));
    let slower = u.max(w);
    let gap = u.abs_diff(w);
    assert!(
        gap <= slower / 2,
        "unknown {u:?} vs wrong password {w:?}: the gap must stay within half the slower one"
    );
}

async fn timed(world: &FakeWorld, req: &LinkRequest, expected: ErrorCode) -> Duration {
    let start = Instant::now();
    assert_eq!(open_err(world, req).await, expected);
    start.elapsed()
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort();
    samples[samples.len() / 2]
}

// Downloads, quarantine, list and revoke (task 5.5).

#[tokio::test]
async fn each_download_is_counted_and_audited() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;
    let req = request(&link.token, Some(t.report.id));
    let bytes = download_bytes(&t.world, &req).await.unwrap();
    assert_eq!(bytes, b"quarterly numbers");

    let events = t.world.uow.events_of(EventKind::LinkDownloaded).await;
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert!(e.audited);
    assert_eq!(e.actor, None);
    assert_eq!(e.node, Some(t.report.id));
    assert_eq!(e.payload["link_id"], link.link.id.to_string());
    assert_eq!(e.payload["client_ip"], "203.0.113.1");
    let state = t.world.uow.state().await;
    assert_eq!(
        state.share_links.links[&(t.world.tenant(), link.link.id)].downloads,
        1
    );
}

#[tokio::test]
async fn folders_have_no_content() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;
    let err = download_through_link(&t.world.services, &request(&link.token, None))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert_eq!(t.world.uow.events_of(EventKind::LinkDownloaded).await, []);
}

#[tokio::test]
async fn quarantined_nodes_are_never_served() {
    let t = tree().await;
    let link = create(&t.world, new_link(t.a.id)).await;
    let mut tx = t.world.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(t.world.tenant(), t.report.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let req = request(&link.token, Some(t.report.id));
    assert_eq!(open_err(&t.world, &req).await, ErrorCode::NotFound);
    let err = download_bytes(&t.world, &req).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let inner = open(&t.world, &request(&link.token, Some(t.b.id)))
        .await
        .unwrap();
    let page = list_link_children(&t.world.services, &inner, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.items, []);
}

#[tokio::test]
async fn links_are_listed_newest_first_and_revoked_once() {
    let t = tree().await;
    let first = create(&t.world, new_link(t.a.id)).await;
    t.world.clock.advance(Duration::from_secs(1));
    let second = create(&t.world, new_link(t.a.id)).await;
    let ctx = t.world.ctx("alice");
    let s = &t.world.services;

    let page = list_links(s, &ctx, t.a.id, &PageRequest::first(10))
        .await
        .unwrap();
    let ids: Vec<_> = page.items.iter().map(|l| l.id).collect();
    assert_eq!(ids, [second.link.id, first.link.id]);

    revoke_link(s, &ctx, first.link.id).await.unwrap();
    revoke_link(s, &ctx, first.link.id).await.unwrap();
    let events = t.world.uow.events_of(EventKind::LinkRevoked).await;
    assert_eq!(events.len(), 1, "revoking twice changes nothing");
    assert!(events[0].audited);
    assert_eq!(events[0].payload["link_id"], first.link.id.to_string());
    let page = list_links(s, &ctx, t.a.id, &PageRequest::first(10))
        .await
        .unwrap();
    assert!(page.items[1].revoked_at.is_some());

    let missing = rustdrive_domain::LinkId::from_uuid(Uuid::from_u128(7));
    let err = revoke_link(s, &ctx, missing).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

// Concurrency, per-link limits, IPv6 networks, the Argon2id gate, passwords the header can
// carry, and downloads that fail before any byte is sent.

fn password_link(node: NodeId) -> CreateLink {
    CreateLink {
        password: Some("hunter2".into()),
        ..new_link(node)
    }
}

/// Runs every request at once and returns their error codes (`None` for a success).
async fn concurrently(world: &FakeWorld, reqs: Vec<LinkRequest>) -> Vec<Option<ErrorCode>> {
    let services = Arc::new(world.services.clone());
    let tasks: Vec<_> = reqs
        .into_iter()
        .map(|req| {
            let services = services.clone();
            tokio::spawn(async move { open_link(&services, &req).await.err().map(|e| e.code()) })
        })
        .collect();
    let mut codes = Vec::new();
    for task in tasks {
        codes.push(task.await.unwrap());
    }
    codes
}

fn count(codes: &[Option<ErrorCode>], code: ErrorCode) -> usize {
    codes.iter().filter(|c| **c == Some(code)).count()
}

fn v6(network: u16, host: u16) -> IpAddr {
    IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, network, host, 0, 0, 1))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_failed_opens_are_counted_before_any_check() {
    let mut world = FakeWorld::new();
    world.services.settings.links.failed_opens = Rate::per_minute(3);
    let t = tree_with(world).await;
    let checks = t.world.services.settings.links.password_checks.clone();
    let before = checks.runs();
    let reqs = (0..10).map(|_| request(&unknown_token(), None)).collect();
    let codes = concurrently(&t.world, reqs).await;
    assert_eq!(count(&codes, ErrorCode::NotFound), 3, "{codes:?}");
    assert_eq!(count(&codes, ErrorCode::RateLimited), 7, "{codes:?}");
    assert_eq!(checks.runs() - before, 3, "only counted opens pay a check");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_wrong_passwords_are_checked_up_to_the_limit_only() {
    let mut world = FakeWorld::new();
    world.services.settings.links.password_attempts = Rate::per_minute(3);
    let t = tree_with(world).await;
    let link = create(&t.world, password_link(t.a.id)).await;
    let checks = t.world.services.settings.links.password_checks.clone();
    let before = checks.runs();
    let reqs = (0..8)
        .map(|_| with_password(request(&link.token, None), "guess"))
        .collect();
    let codes = concurrently(&t.world, reqs).await;
    assert_eq!(count(&codes, ErrorCode::PasswordRequired), 3, "{codes:?}");
    assert_eq!(count(&codes, ErrorCode::RateLimited), 5, "{codes:?}");
    assert_eq!(checks.runs() - before, 3);
}

#[tokio::test]
async fn the_right_password_costs_no_attempt() {
    let mut world = FakeWorld::new();
    world.services.settings.links.password_attempts = Rate::per_minute(2);
    let t = tree_with(world).await;
    let link = create(&t.world, password_link(t.a.id)).await;
    let right = with_password(request(&link.token, None), "hunter2");
    for _ in 0..5 {
        open(&t.world, &right).await.unwrap();
    }
    let wrong = with_password(request(&link.token, None), "guess");
    for _ in 0..2 {
        assert_eq!(
            open_err(&t.world, &wrong).await,
            ErrorCode::PasswordRequired
        );
    }
    assert_eq!(open_err(&t.world, &right).await, ErrorCode::RateLimited);
}

#[tokio::test]
async fn wrong_passwords_are_limited_per_link_across_clients() {
    let mut world = FakeWorld::new();
    world.services.settings.links.link_password_attempts = Rate::per_minute(3);
    let t = tree_with(world).await;
    let link = create(&t.world, password_link(t.a.id)).await;
    let other = create(&t.world, password_link(t.a.id)).await;
    for n in 0..3 {
        let mut wrong = with_password(request(&link.token, None), "guess");
        wrong.client_ip = Some(ip(10 + n));
        assert_eq!(
            open_err(&t.world, &wrong).await,
            ErrorCode::PasswordRequired
        );
    }
    let mut fresh = with_password(request(&link.token, None), "hunter2");
    fresh.client_ip = Some(ip(50));
    assert_eq!(
        open_err(&t.world, &fresh).await,
        ErrorCode::RateLimited,
        "a new address does not reset the link's limit"
    );
    let mut elsewhere = with_password(request(&other.token, None), "hunter2");
    elsewhere.client_ip = Some(ip(50));
    open(&t.world, &elsewhere).await.unwrap();
}

#[tokio::test]
async fn ipv6_clients_in_one_64_network_share_their_limits() {
    let mut world = FakeWorld::new();
    world.services.settings.links.failed_opens = Rate::per_minute(2);
    let t = tree_with(world).await;
    let link = create(&t.world, new_link(t.a.id)).await;
    for host in 1..=2 {
        let mut req = request(&unknown_token(), None);
        req.client_ip = Some(v6(1, host));
        assert_eq!(open_err(&t.world, &req).await, ErrorCode::NotFound);
    }
    let mut same_network = request(&link.token, None);
    same_network.client_ip = Some(v6(1, 0xffff));
    assert_eq!(
        open_err(&t.world, &same_network).await,
        ErrorCode::RateLimited
    );
    let mut next_network = request(&link.token, None);
    next_network.client_ip = Some(v6(2, 1));
    open(&t.world, &next_network).await.unwrap();
}

#[tokio::test]
async fn a_full_password_gate_answers_503_and_counts_nothing() {
    let mut world = FakeWorld::new();
    world.services.settings.links.password_checks = PasswordChecks::new(1);
    world.services.settings.links.password_attempts = Rate::per_minute(1);
    world.services.settings.links.failed_opens = Rate::per_minute(1);
    let t = tree_with(world).await;
    let link = create(&t.world, password_link(t.a.id)).await;
    let held = t.world.services.settings.links.password_checks.saturate();
    let wrong = with_password(request(&link.token, None), "guess");
    for _ in 0..3 {
        let err = open(&t.world, &wrong).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::Unavailable);
        assert!(err.retry_after().is_some());
    }
    // A failed open is counted when it arrives, before its check (another client here).
    let mut unknown = request(&unknown_token(), None);
    unknown.client_ip = Some(ip(2));
    assert_eq!(open_err(&t.world, &unknown).await, ErrorCode::Unavailable);
    drop(held);
    let right = with_password(request(&link.token, None), "hunter2");
    open(&t.world, &right).await.unwrap();
    assert_eq!(
        open_err(&t.world, &wrong).await,
        ErrorCode::PasswordRequired,
        "the 503s took no attempt"
    );
}

#[tokio::test]
async fn graph_outages_are_not_failed_opens() {
    let mut world = FakeWorld::with_authz(TestAuthz::Rebac);
    world.services.settings.links.failed_opens = Rate::per_minute(1);
    let t = tree_with(world).await;
    let link = create(&t.world, new_link(t.a.id)).await;
    t.world.graph.set_unavailable(true);
    let req = request(&link.token, None);
    for _ in 0..3 {
        assert_eq!(open_err(&t.world, &req).await, ErrorCode::Unavailable);
    }
    t.world.graph.set_unavailable(false);
    open(&t.world, &req).await.unwrap();
}

#[tokio::test]
async fn link_passwords_are_what_the_header_can_carry() {
    let t = tree().await;
    let ctx = t.world.ctx("alice");
    let bad = [
        "café",
        "pässword",
        " pw",
        "pw ",
        "tab\there",
        "new\nline",
        "\u{7f}",
    ];
    for password in bad {
        let cmd = CreateLink {
            password: Some(password.into()),
            ..new_link(t.a.id)
        };
        let err = create_link(&t.world.services, &ctx, cmd).await.unwrap_err();
        assert_eq!(err.code(), ErrorCode::InvalidRequest, "{password:?}");
    }
    let cmd = CreateLink {
        password: Some("open sesame ~!".into()),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    let right = with_password(request(&link.token, None), "open sesame ~!");
    open(&t.world, &right).await.unwrap();
}

#[tokio::test]
async fn a_download_that_cannot_be_opened_is_not_counted() {
    let t = tree().await;
    let cmd = CreateLink {
        max_downloads: Some(1),
        ..new_link(t.a.id)
    };
    let link = create(&t.world, cmd).await;
    for key in t.world.blobs.keys() {
        t.world.blobs.delete(&key).await.unwrap();
    }
    let req = request(&link.token, Some(t.report.id));
    assert!(
        download_through_link(&t.world.services, &req)
            .await
            .is_err()
    );
    let state = t.world.uow.state().await;
    assert_eq!(
        state.share_links.links[&(t.world.tenant(), link.link.id)].downloads,
        0
    );
    drop(state);
    assert_eq!(t.world.uow.events_of(EventKind::LinkDownloaded).await, []);
}
