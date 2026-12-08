//! The preview and the confirmed publish (tasks 5.2, 5.7 and 5.10).

use rustdrive_domain::{
    CreditRef, CreditRefKind, EventKind, SiteState, SiteTarget, SubjectId, Winston,
};

use super::*;
use crate::error::ErrorCode;
use crate::usecases::sites::build;
use crate::usecases::tree::{CreateNode, NewKind, create_node, trash_node};
use crate::usecases::upload::testing::upload_to;
use crate::usecases::upload::{SimpleUpload, simple_upload, target_from};

fn code(result: Result<impl std::fmt::Debug, AppError>) -> ErrorCode {
    result.expect_err("the request must fail").code()
}

#[tokio::test]
async fn a_preview_lists_what_becomes_public_and_creates_nothing() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let preview = preview_as(&s, &alice, request(&s, SiteTarget::Rustdrive, "handbook"))
        .await
        .unwrap();
    assert_eq!(preview.file_count, 2);
    assert_eq!(preview.total_bytes, 16);
    assert_eq!(preview.skipped, 0);
    assert_eq!(preview.url, "https://handbook.sites.localhost");
    assert!(
        preview.notice.contains("public in plaintext"),
        "{}",
        preview.notice
    );
    assert!(!preview.permanent() && preview.cost.is_none());
    assert_ne!(preview.token.token, "");
    let state = s.world.uow.state().await;
    assert!(state.sites.sites.is_empty());
    assert!(state.site_snapshots.snapshots.is_empty());
    let events = s.world.uow.events_of(EventKind::SitePublished).await;
    assert_eq!(events.len(), 0);
}

#[tokio::test]
async fn an_arweave_preview_states_permanence_and_the_cost() {
    let s = setup().await;
    s.world.arweave.set_price_per_byte(10);
    let alice = publisher(&s.world, "alice");
    let preview = preview_as(&s, &alice, request(&s, SiteTarget::Arweave, "forever"))
        .await
        .unwrap();
    assert!(preview.permanent());
    assert!(
        preview.notice.contains("never be removed"),
        "{}",
        preview.notice
    );
    // 16 bytes at 10 winston, plus the 10 % margin.
    assert_eq!(preview.cost, Some(Winston::new(176)));
}

#[tokio::test]
async fn publishing_needs_the_permission_and_manage_access() {
    let s = setup().await;
    let plain = s.world.ctx("alice");
    let cmd = request(&s, SiteTarget::Rustdrive, "handbook");
    assert_eq!(
        code(preview_as(&s, &plain, cmd.clone()).await),
        ErrorCode::Forbidden
    );
    let stranger = publisher(&s.world, "mallory");
    assert_eq!(
        code(preview_as(&s, &stranger, cmd).await),
        ErrorCode::NotFound
    );

    let shared = shared_setup().await;
    let bob = publisher(&shared.world, "bob");
    let cmd = request(&shared, SiteTarget::Rustdrive, "team");
    assert_eq!(
        code(preview_as(&shared, &bob, cmd).await),
        ErrorCode::Forbidden
    );
    let organizer = publisher(&shared.world, "alice");
    let cmd = request(&shared, SiteTarget::Rustdrive, "team");
    assert!(preview_as(&shared, &organizer, cmd).await.is_ok());
}

#[tokio::test]
async fn a_confirmed_rustdrive_publish_is_served_at_once_and_audited() {
    let s = setup().await;
    let view = publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    assert_eq!(view.site.state, SiteState::Published);
    assert_eq!(view.file_count, 2);
    assert_eq!(view.url, "https://handbook.sites.localhost");
    let snapshot = view.site.current_snapshot.unwrap();
    let state = s.world.uow.state().await;
    let paths: Vec<&str> = state
        .site_snapshots
        .files
        .values()
        .filter(|f| f.snapshot == snapshot)
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(paths, ["about.html", "index.html"]);
    assert!(
        state.jobs.jobs.is_empty(),
        "the Rustdrive target builds nothing"
    );

    let events = s.world.uow.events_of(EventKind::SitePublished).await;
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert!(e.audited);
    assert_eq!(e.node, Some(s.folder.id));
    assert_eq!(e.actor, Some(SubjectId::new("alice")));
    assert_eq!(e.payload["target"], "rustdrive");
    assert_eq!(e.payload["snapshotId"], snapshot.to_string());
    assert_eq!(e.payload["fileCount"], 2);
    assert_eq!(e.payload["url"], "https://handbook.sites.localhost");
    assert_eq!(e.payload["republish"], false);
}

#[tokio::test]
async fn a_token_is_refused_once_the_folder_changed() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let cmd = request(&s, SiteTarget::Rustdrive, "handbook");
    let preview = preview_as(&s, &alice, cmd.clone()).await.unwrap();
    seed(&s.world, &s.folder, "new.html", b"new").await;
    let result = confirm_as(&s, &alice, cmd, &preview.token.token).await;
    assert_eq!(code(result), ErrorCode::ConfirmationInvalid);
    assert!(s.world.uow.state().await.sites.sites.is_empty());
}

#[tokio::test]
async fn a_token_is_bound_to_the_request() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let preview = preview_as(&s, &alice, request(&s, SiteTarget::Rustdrive, "handbook"))
        .await
        .unwrap();
    let mut other = request(&s, SiteTarget::Rustdrive, "handbook");
    other.spa_fallback = true;
    let result = confirm_as(&s, &alice, other, &preview.token.token).await;
    assert_eq!(code(result), ErrorCode::ConfirmationInvalid);
}

#[tokio::test]
async fn a_slug_taken_in_any_tenant_is_409() {
    let s = setup().await;
    foreign_site(&s.world, "handbook").await;
    let alice = publisher(&s.world, "alice");
    let result = preview_as(&s, &alice, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    assert_eq!(code(result), ErrorCode::SlugTaken);
}

#[tokio::test]
async fn edits_after_publish_keep_the_snapshot_and_republish_takes_a_new_one() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let first = publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let first_snapshot = first.site.current_snapshot.unwrap();
    let before: Vec<_> = snapshot_files(&s, first_snapshot).await;

    let index = s
        .world
        .uow
        .state()
        .await
        .site_snapshots
        .files
        .values()
        .find(|f| f.path.as_str() == "index.html")
        .unwrap()
        .node;
    let target = target_from(None, None, Some(index)).unwrap();
    upload_to(&s.world, &alice, target, b"<h1>edited</h1>").await;
    assert_eq!(snapshot_files(&s, first_snapshot).await, before);

    let second = publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let second_snapshot = second.site.current_snapshot.unwrap();
    assert_ne!(second_snapshot, first_snapshot);
    assert_eq!(second.site.id, first.site.id);
    assert_ne!(snapshot_files(&s, second_snapshot).await, before);
    let events = s.world.uow.events_of(EventKind::SitePublished).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].payload["republish"], true);
}

async fn snapshot_files(
    s: &Setup,
    snapshot: rustdrive_domain::SnapshotId,
) -> Vec<(String, rustdrive_domain::VersionId)> {
    let state = s.world.uow.state().await;
    state
        .site_snapshots
        .files
        .values()
        .filter(|f| f.snapshot == snapshot)
        .map(|f| (f.path.as_str().to_owned(), f.version))
        .collect()
}

#[tokio::test]
async fn an_overlong_content_type_falls_back_to_the_extension() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let target = target_from(Some(s.folder.id), Some("odd.css".into()), None).unwrap();
    let body = bytes::Bytes::from_static(b"a{}");
    let cmd = SimpleUpload {
        target,
        mime_type: format!("text/x-{}", "a".repeat(300)),
        body: Box::pin(futures::stream::iter([Ok(body)])),
    };
    simple_upload(&s.world.services, &alice, cmd).await.unwrap();
    let view = publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let snapshot = view.site.current_snapshot.unwrap();
    let state = s.world.uow.state().await;
    let odd = state
        .site_snapshots
        .files
        .values()
        .find(|f| f.snapshot == snapshot && f.path.as_str() == "odd.css")
        .unwrap();
    assert_eq!(odd.mime_type, "text/css");
}

#[tokio::test]
async fn republishing_to_another_target_is_409() {
    let s = setup().await;
    publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let alice = publisher(&s.world, "alice");
    let result = preview_as(&s, &alice, request(&s, SiteTarget::Ipfs, "handbook")).await;
    assert_eq!(code(result), ErrorCode::Conflict);
}

#[tokio::test]
async fn trashed_files_and_shortcuts_are_skipped_and_counted() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let old = seed(&s.world, &s.folder, "old.html", b"old").await;
    trash_node(&s.world.services, &alice, old.node.id)
        .await
        .unwrap();
    let shortcut_target = seed(&s.world, &s.folder, "target.txt", b"t").await;
    create_node(
        &s.world.services,
        &alice,
        CreateNode {
            parent: s.folder.id,
            name: "shortcut".into(),
            kind: NewKind::Shortcut {
                target: shortcut_target.node.id,
            },
            description: None,
        },
    )
    .await
    .unwrap();
    let preview = preview_as(&s, &alice, request(&s, SiteTarget::Rustdrive, "handbook"))
        .await
        .unwrap();
    assert_eq!(preview.file_count, 3, "index, about and target.txt");
    assert_eq!(preview.skipped, 2, "the trashed file and the shortcut");
}

#[tokio::test]
async fn quarantined_files_never_reach_a_snapshot() {
    let s = setup().await;
    let alice = publisher(&s.world, "alice");
    let pending = seed(&s.world, &s.folder, "pending.html", b"unscanned").await;
    let mut tx = s.world.uow.begin().await.unwrap();
    tx.tree()
        .quarantine(s.folder.tenant, pending.node.id)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let preview = preview_as(&s, &alice, request(&s, SiteTarget::Rustdrive, "handbook"))
        .await
        .unwrap();
    assert_eq!(preview.file_count, 2, "index and about only");
    assert_eq!(preview.total_bytes, 16);
}

#[tokio::test]
async fn ipfs_and_arweave_snapshots_are_bounded() {
    let mut s = setup().await;
    s.world.services.settings.sites.max_files = 1;
    let alice = publisher(&s.world, "alice");
    let result = preview_as(&s, &alice, request(&s, SiteTarget::Ipfs, "handbook")).await;
    assert_eq!(code(result), ErrorCode::PayloadTooLarge);
    // The Rustdrive target serves the snapshot rows and has no bound.
    assert!(
        preview_as(&s, &alice, request(&s, SiteTarget::Rustdrive, "handbook"))
            .await
            .is_ok()
    );
    s.world.services.settings.sites.max_files = 10;
    s.world.services.settings.sites.max_total_bytes = 15;
    let result = preview_as(&s, &alice, request(&s, SiteTarget::Arweave, "handbook")).await;
    assert_eq!(code(result), ErrorCode::PayloadTooLarge);
}

#[tokio::test]
async fn an_ipfs_publish_builds_in_the_background() {
    let s = setup().await;
    let mut cmd = request(&s, SiteTarget::Ipfs, "handbook");
    cmd.custom_domain = Some("docs.example.com".into());
    let view = publish(&s, cmd).await;
    assert_eq!(view.site.state, SiteState::Building);
    assert_eq!(view.url, "https://docs.example.com");
    let jobs: Vec<_> = s.world.uow.state().await.jobs.jobs.into_values().collect();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].kind, build::KIND);
    assert_eq!(
        jobs[0].payload["snapshot"],
        view.site.current_snapshot.unwrap().to_string()
    );
}

#[tokio::test]
async fn an_arweave_publish_reserves_credits_or_is_402() {
    let s = setup().await;
    s.world.arweave.set_price_per_byte(10);
    let alice = publisher(&s.world, "alice");
    let cmd = request(&s, SiteTarget::Arweave, "forever");
    let preview = preview_as(&s, &alice, cmd.clone()).await.unwrap();
    let result = confirm_as(&s, &alice, cmd.clone(), &preview.token.token).await;
    assert_eq!(code(result), ErrorCode::InsufficientCredits);
    assert!(s.world.uow.state().await.sites.sites.is_empty());

    grant(&s, Winston::new(1_000)).await;
    let view = publish(&s, cmd).await;
    assert_eq!(view.site.state, SiteState::Building);
    let state = s.world.uow.state().await;
    let reference = CreditRef {
        kind: CreditRefKind::Site,
        id: view.site.current_snapshot.unwrap().as_uuid(),
    };
    let reserved = state.credits.reservations[&(s.world.tenant(), reference)];
    assert_eq!(reserved, (Winston::new(176), false));
}

#[tokio::test]
async fn an_arweave_token_is_refused_once_the_price_moved() {
    let s = setup().await;
    grant(&s, Winston::new(1_000)).await;
    s.world.arweave.set_price_per_byte(10);
    let alice = publisher(&s.world, "alice");
    let cmd = request(&s, SiteTarget::Arweave, "forever");
    let preview = preview_as(&s, &alice, cmd.clone()).await.unwrap();
    s.world.arweave.set_price_per_byte(11);
    let result = confirm_as(&s, &alice, cmd, &preview.token.token).await;
    assert_eq!(code(result), ErrorCode::ConfirmationInvalid);
    let state = s.world.uow.state().await;
    assert!(state.sites.sites.is_empty());
    assert!(state.credits.reservations.is_empty());
}

async fn grant(s: &Setup, amount: Winston) {
    let mut tx = s.world.uow.begin().await.unwrap();
    let now = s.world.clock.now();
    tx.credits()
        .grant(s.world.tenant(), amount, &SubjectId::new("operator"), now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn options_must_fit_the_target_and_the_node_must_be_configured() {
    let mut s = setup().await;
    let alice = publisher(&s.world, "alice");
    let mut cmd = request(&s, SiteTarget::Rustdrive, "handbook");
    cmd.custom_domain = Some("docs.example.com".into());
    // 400 `invalid_request`, not C17's 422: see design.md, "Contract refinements".
    let err = preview_as(&s, &alice, cmd).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);
    assert!(
        err.detail()
            .contains("customDomain: only for the ipfs target"),
        "{}",
        err.detail()
    );
    let reserved = request(&s, SiteTarget::Rustdrive, "admin");
    assert_eq!(
        code(preview_as(&s, &alice, reserved).await),
        ErrorCode::InvalidRequest
    );

    s.world.services.settings.sites.domain = None;
    let cmd = request(&s, SiteTarget::Rustdrive, "handbook");
    assert_eq!(
        code(preview_as(&s, &alice, cmd).await),
        ErrorCode::Unavailable
    );
    let publishing = crate::publishing::Publishing::off();
    let cmd = request(&s, SiteTarget::Ipfs, "handbook");
    let result = publish_site(&s.world.services, &publishing, &alice, cmd).await;
    assert_eq!(code(result), ErrorCode::Unavailable);
}
