//! The search use case over the fakes: the scope (drives, user, group and organization
//! shares), the confirmation of every batch by the graph, the batch cap, the cursor, and the
//! `labels` expansion.
//!
//! Tests that share nodes run over `RebacAuthz` (the fake graph mirrors grants and group
//! memberships); the others over the backend `RUSTDRIVE_TEST_AUTHZ` picks.

use std::time::Duration;

use rustdrive_domain::{Node, NodeId, ShareRole, Subject, SubjectId};

use super::*;
use crate::error::ErrorCode;
use crate::fakes::{FakeWorld, TestAuthz};
use crate::ports::{Clock, SearchOrderKey, ShareEntry};
use crate::uow::UnitOfWork;
use crate::usecases::sharing::grants::{self, NewGrant};
use crate::usecases::sharing::groups;
use crate::usecases::tree::{CreateFolder, create_folder};
use crate::usecases::upload::testing::{provision_keys, upload_bytes};

fn rebac() -> FakeWorld {
    FakeWorld::with_authz(TestAuthz::Rebac)
}

/// Alice's personal drive with `hr/salaries.xlsx` and `docs/plan.txt`; bob and carol joined.
struct Env {
    world: FakeWorld,
    root: Node,
    hr: Node,
    docs: Node,
}

async fn env(world: FakeWorld) -> Env {
    provision_keys(&world).await;
    for who in ["alice", "bob", "carol"] {
        world.join(who).await;
    }
    let (_, root) = world.personal_drive("alice").await;
    let hr = folder(&world, root.id, "hr").await;
    let docs = folder(&world, root.id, "docs").await;
    upload(&world, hr.id, "salaries.xlsx").await;
    upload(&world, docs.id, "plan.txt").await;
    Env {
        world,
        root,
        hr,
        docs,
    }
}

async fn folder(world: &FakeWorld, parent: NodeId, name: &str) -> Node {
    let cmd = CreateFolder {
        parent,
        name: name.to_owned(),
    };
    create_folder(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap()
}

/// Uploads `name` as alice, one second after the previous change.
async fn upload(world: &FakeWorld, parent: NodeId, name: &str) -> Node {
    world.clock.advance(Duration::from_secs(1));
    upload_bytes(world, &world.ctx("alice"), parent, name, b"x")
        .await
        .node
}

async fn share(world: &FakeWorld, node: NodeId, subject: Subject) {
    let cmd = NewGrant {
        node,
        subject,
        role: ShareRole::Viewer,
    };
    grants::grant(&world.services, &world.ctx("alice"), cmd)
        .await
        .unwrap();
}

fn bob() -> Subject {
    Subject::User(SubjectId::new("bob"))
}

/// A `share_index` row for `who` on `node` without any relationship: a grant revoked in the
/// graph that the index has not caught up with.
async fn stale_share(world: &FakeWorld, node: NodeId, who: &str) {
    let entry = ShareEntry {
        tenant: world.tenant(),
        subject: Subject::User(SubjectId::new(who)),
        node,
        role: ShareRole::Viewer,
        shared_by: SubjectId::new("alice"),
        shared_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.share_index().upsert(&entry).await.unwrap();
    tx.commit().await.unwrap();
}

fn cmd(query: &str) -> SearchFiles {
    SearchFiles {
        query: query.to_owned(),
        order: SearchOrder::default(),
        after: None,
        page_size: DEFAULT_PAGE_SIZE,
    }
}

async fn run(world: &FakeWorld, who: &str, cmd: SearchFiles) -> Result<Page<NodeView>, AppError> {
    search_files(&world.services, &world.ctx(who), cmd).await
}

fn names(page: &Page<NodeView>) -> Vec<&str> {
    page.items.iter().map(|v| v.node.name.as_str()).collect()
}

/// Every page of `cmd` for `who`; each page's names.
async fn walk(world: &FakeWorld, who: &str, mut cmd: SearchFiles) -> Vec<Vec<String>> {
    let mut pages = Vec::new();
    loop {
        let page = run(world, who, cmd.clone()).await.unwrap();
        pages.push(names(&page).iter().map(|n| (*n).to_owned()).collect());
        match page.next {
            Some(next) => cmd.after = Some(next),
            None => return pages,
        }
    }
}

/// Search spec, "Unreadable match is hidden" and "Readable match through a share".
#[tokio::test]
async fn an_unreadable_match_is_hidden_until_it_is_shared() {
    let e = env(rebac()).await;
    let calls = e.world.graph.calls();
    let page = run(&e.world, "bob", cmd(r#"name ~ "salaries""#))
        .await
        .unwrap();
    assert_eq!(page.items, []);
    assert!(page.next.is_none());
    assert_eq!(
        e.world.graph.calls(),
        calls,
        "an empty scope reads no candidate and checks none"
    );

    share(&e.world, e.hr.id, bob()).await;
    let page = run(&e.world, "bob", cmd(r#"name ~ "salaries""#))
        .await
        .unwrap();
    assert_eq!(names(&page), ["salaries.xlsx"]);
    let page = run(&e.world, "bob", cmd(r#"name ~ "plan""#)).await.unwrap();
    assert!(page.items.is_empty(), "docs is not shared with bob");
}

/// Decision C8: shares with the caller's groups and organization widen the scope too.
#[tokio::test]
async fn group_and_organization_shares_are_in_scope() {
    let e = env(rebac()).await;
    let admin = e.world.admin_ctx("root");
    let group = groups::create_group(&e.world.services, &admin, "HR")
        .await
        .unwrap()
        .group;
    groups::add_member(&e.world.services, &admin, group.id, SubjectId::new("bob"))
        .await
        .unwrap();
    share(&e.world, e.hr.id, Subject::Group(group.id)).await;
    let org = e.world.uow.state().await.tenants.tenants[&e.world.tenant()]
        .org
        .clone();
    share(&e.world, e.docs.id, Subject::Org(org)).await;

    let bob = walk(&e.world, "bob", cmd(r#"name ~ "a""#)).await;
    let carol = walk(&e.world, "carol", cmd(r#"name ~ "a""#)).await;

    assert_eq!(bob, [["plan.txt", "salaries.xlsx"]], "newest change first");
    assert_eq!(carol, [["plan.txt"]], "carol is not in the group");
}

/// Design D-3.4 step 3: a grant revoked in the graph before the index caught up hides its
/// nodes, because every batch is confirmed.
#[tokio::test]
async fn a_share_revoked_before_the_search_hides_its_nodes() {
    let e = env(rebac()).await;
    stale_share(&e.world, e.hr.id, "bob").await;
    let calls = e.world.graph.calls();

    let page = run(&e.world, "bob", cmd(r#"name ~ "salaries""#))
        .await
        .unwrap();

    assert_eq!(page.items, []);
    assert!(page.next.is_none());
    assert!(e.world.graph.calls() > calls, "the candidate was checked");
}

/// An undetermined answer of the graph fails the search (503); it never hides or shows a node.
#[tokio::test]
async fn an_unavailable_graph_fails_the_search() {
    let e = env(rebac()).await;
    share(&e.world, e.hr.id, bob()).await;
    e.world.graph.set_unavailable(true);
    let err = run(&e.world, "bob", cmd(r#"name ~ "salaries""#))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);
}

/// The owner finds their files by any order, page by page, each exactly once.
#[tokio::test]
async fn pages_follow_the_cursor_in_every_order() {
    let e = env(FakeWorld::new()).await;
    for i in 0..5 {
        upload(&e.world, e.docs.id, &format!("r{i}.pdf")).await;
    }
    let mut by_size = cmd(r#"name ~ ".pdf""#);
    by_size.page_size = 2;
    let newest = walk(&e.world, "alice", by_size.clone()).await;
    assert_eq!(
        newest,
        [
            vec!["r4.pdf", "r3.pdf"],
            vec!["r2.pdf", "r1.pdf"],
            vec!["r0.pdf"]
        ]
    );

    by_size.order = SearchOrder {
        key: SearchOrderKey::Name,
        descending: false,
    };
    let pages = walk(&e.world, "alice", by_size).await;
    assert_eq!(
        pages.concat(),
        ["r0.pdf", "r1.pdf", "r2.pdf", "r3.pdf", "r4.pdf"]
    );
}

/// Design D-3.4 step 5: after `search.max_batches` batches the page ends, short or empty,
/// with a cursor; the next page continues after the last candidate examined.
#[tokio::test]
async fn the_batch_cap_ends_a_page_early_with_a_cursor() {
    let mut world = rebac();
    world.services.settings.search.batch_size = 2;
    world.services.settings.search.max_batches = 2;
    let e = env(world).await;
    let hidden = folder(&e.world, e.root.id, "hidden").await;
    for i in 0..6 {
        upload(&e.world, hidden.id, &format!("h{i}.txt")).await;
    }
    let visible = folder(&e.world, e.root.id, "visible").await;
    let found = upload(&e.world, visible.id, "v.txt").await;
    // Bob's scope holds both folders; the graph confirms only `visible`.
    stale_share(&e.world, hidden.id, "bob").await;
    share(&e.world, visible.id, bob()).await;

    let mut q = cmd(r#"name ~ ".txt""#);
    q.order.descending = false;
    let first = run(&e.world, "bob", q.clone()).await.unwrap();
    assert!(first.items.is_empty(), "four candidates, none readable");
    let cursor = first.next.clone().expect("candidates are left");

    q.after = Some(cursor);
    let second = run(&e.world, "bob", q).await.unwrap();
    assert_eq!(names(&second), ["v.txt"]);
    assert!(second.next.is_none());
    assert_eq!(second.items[0].node.id, found.id);
}

/// A full page stops at the result that filled it, so nothing after it is skipped.
#[tokio::test]
async fn a_full_page_continues_after_its_last_result() {
    let e = env(FakeWorld::new()).await;
    for i in 0..4 {
        upload(&e.world, e.docs.id, &format!("n{i}.md")).await;
    }
    let mut q = cmd(r#"name ~ ".md""#);
    q.page_size = 3;
    let pages = walk(&e.world, "alice", q).await;
    assert_eq!(pages, [vec!["n3.md", "n2.md", "n1.md"], vec!["n0.md"]]);
}

/// A caller who reads every match pays for the page's checks only, not for the whole batch of
/// candidates (130 here).
#[tokio::test]
async fn a_page_checks_only_the_candidates_it_needs() {
    let e = env(rebac()).await;
    for i in 0..130 {
        upload(&e.world, e.docs.id, &format!("r{i}.pdf")).await;
    }
    let mut q = cmd(r#"name ~ ".pdf""#);
    q.page_size = 2;
    let before = e.world.graph.calls();
    let page = run(&e.world, "alice", q).await.unwrap();
    assert_eq!(names(&page), ["r129.pdf", "r128.pdf"]);
    assert_eq!(
        e.world.graph.calls() - before,
        2,
        "one bulk check for the scope and one for the candidates"
    );
}

/// When some of the first candidates are unreadable, the rest of the batch is checked too.
#[tokio::test]
async fn unreadable_candidates_do_not_end_a_page_early() {
    let e = env(rebac()).await;
    let visible = folder(&e.world, e.root.id, "visible").await;
    let hidden = folder(&e.world, e.root.id, "hidden").await;
    for i in 0..3 {
        upload(&e.world, visible.id, &format!("v{i}.txt")).await;
    }
    for i in 0..3 {
        upload(&e.world, hidden.id, &format!("h{i}.txt")).await;
    }
    stale_share(&e.world, hidden.id, "bob").await;
    share(&e.world, visible.id, bob()).await;
    let mut q = cmd(r#"name ~ ".txt""#);
    q.page_size = 2;
    let pages = walk(&e.world, "bob", q).await;
    assert_eq!(pages, [vec!["v2.txt", "v1.txt"], vec!["v0.txt"]]);
}

/// Decision C8: a share root inside a drive the caller reads adds nothing to the scope, and at
/// most `search.max_share_roots` rows are read, newest first.
#[tokio::test]
async fn the_scope_keeps_roots_outside_readable_drives_up_to_the_cap() {
    let mut world = rebac();
    world.services.settings.search.max_share_roots = 1;
    let e = env(world).await;
    share(&e.world, e.hr.id, bob()).await;
    e.world.clock.advance(Duration::from_secs(1));
    share(&e.world, e.docs.id, bob()).await;

    let scope = scope::search_scope(&e.world.services, &e.world.ctx("bob"))
        .await
        .unwrap();
    assert_eq!(scope.drives, []);
    assert_eq!(scope.roots, [e.docs.id], "the newest share only");

    let alice = scope::search_scope(&e.world.services, &e.world.ctx("alice"))
        .await
        .unwrap();
    assert_eq!(alice.drives.len(), 1);
    assert_eq!(alice.roots, []);
    let (bobs, _) = e.world.personal_drive("bob").await;
    stale_share(&e.world, e.hr.id, "alice").await;
    let alice = scope::search_scope(&e.world.services, &e.world.ctx("alice"))
        .await
        .unwrap();
    assert!(alice.roots.is_empty(), "hr lies in alice's own drive");
    assert!(!alice.drives.contains(&bobs.id));
}

#[tokio::test]
async fn a_malformed_query_or_cursor_is_rejected() {
    let e = env(FakeWorld::new()).await;
    let err = run(&e.world, "alice", cmd(r#"label:finance AND (name ~ "q4""#))
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidQuery);

    let mut q = cmd(r#"name ~ "a""#);
    q.after = Some(PageCursor("garbage".into()));
    let err = run(&e.world, "alice", q).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
}

/// Decision C10: the labels of a page are one read; a node without labels is absent.
#[tokio::test]
async fn labels_of_a_page_are_one_read() {
    use crate::usecases::labels::{NewLabel, attach_label, create_label};
    let e = env(FakeWorld::new()).await;
    let alice = e.world.ctx("alice");
    let new = NewLabel {
        name: "finance".into(),
        color: "#2e7d32".into(),
    };
    let label = create_label(&e.world.services, &alice, new).await.unwrap();
    attach_label(&e.world.services, &alice, e.hr.id, label.id)
        .await
        .unwrap();

    let labels = labels_of(&e.world.services, &alice, &[e.hr.id, e.docs.id])
        .await
        .unwrap();

    assert_eq!(labels.len(), 1);
    assert_eq!(labels[&e.hr.id][0].name.as_str(), "finance");
    assert!(
        labels_of(&e.world.services, &alice, &[])
            .await
            .unwrap()
            .is_empty()
    );
}
