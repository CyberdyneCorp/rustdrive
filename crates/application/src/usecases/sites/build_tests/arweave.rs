//! The Arweave target (task 5.5), on `FakeArweave`: one submission, confirmation tracking,
//! credits settled or refunded.

use std::time::Duration;

use rustdrive_domain::{EventKind, SiteState, SiteTarget, Winston};
use serde_json::Value;

use super::{Env, FILES};
use crate::jobs::JobHandler;
use crate::ports::Clock;
use crate::ports::arweave::Tag;
use crate::uow::UnitOfWork;

/// The manifest the fake stored and the data of the item it maps `path` to.
fn resolve(env: &Env, path: &str) -> Option<Vec<u8>> {
    let items = env.world.arweave.items();
    let manifest = items.iter().find(|i| {
        i.tags.contains(&Tag::new(
            "Content-Type",
            "application/x.arweave-manifest+json",
        ))
    })?;
    let manifest: Value = serde_json::from_slice(&manifest.data).ok()?;
    let id = manifest["paths"][path]["id"].as_str()?;
    let item = items.iter().find(|i| i.id.as_str() == id)?;
    Some(item.data.to_vec())
}

fn manifest(env: &Env) -> Value {
    let items = env.world.arweave.items();
    serde_json::from_slice(&items.last().unwrap().data).unwrap()
}

#[tokio::test]
async fn files_and_manifest_go_in_one_submission_and_confirm_with_settled_credits() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.reserve(&site, 1_000, 300).await;
    env.build(&site).await.unwrap();

    let arweave = &env.world.arweave;
    let submissions = arweave.submissions();
    assert_eq!(submissions.len(), 1);
    assert_eq!(submissions[0].item_ids.len(), FILES.len() + 1);
    assert_eq!(resolve(&env, "index.html").unwrap(), FILES[0].1);
    assert_eq!(resolve(&env, "docs/guide.html").unwrap(), FILES[2].1);
    let index = &arweave.items()[0];
    assert!(index.tags.contains(&Tag::new("Content-Type", "text/html")));
    assert_eq!(manifest(&env)["index"]["path"], "index.html");
    assert!(manifest(&env).get("fallback").is_none());
    // Still building, the reservation held, until the network confirms.
    assert_eq!(env.site_row(site.id).await.state, SiteState::Building);
    assert_eq!(env.balance().await, Winston::new(700));

    arweave.confirm(&submissions[0], 1);
    env.run_queued_builds().await;

    let built = env.site_row(site.id).await;
    assert_eq!(built.state, SiteState::Published);
    let manifest_id = built.arweave_manifest_id.clone().unwrap();
    assert_eq!(submissions[0].item_ids.last(), Some(&manifest_id));
    assert_eq!(env.balance().await, Winston::new(700));
    let ledger = {
        let mut tx = env.world.uow.begin().await.unwrap();
        let page = crate::ports::page::PageRequest::first(10);
        tx.credits()
            .ledger(env.world.tenant(), &page)
            .await
            .unwrap()
    };
    let kinds: Vec<_> = ledger.items.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(kinds, ["settle", "reserve", "grant"]);
    let events = env.events(EventKind::SitePublished).await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].payload["url"],
        format!("ar://{}", manifest_id.as_str())
    );
    assert_eq!(env.queued_builds().await.len(), 0);
}

#[tokio::test]
async fn polls_wait_until_the_threshold_then_stop() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.build(&site).await.unwrap();
    let queued = env.queued_builds().await;
    assert_eq!(queued.len(), 1);
    let due = queued[0].run_at - env.world.clock.now();
    assert_eq!(due, time::Duration::minutes(1));

    env.world.clock.advance(Duration::from_mins(1));
    env.run_queued_builds().await;
    assert_eq!(env.queued_builds().await.len(), 1, "pending: polled again");
    assert_eq!(env.site_row(site.id).await.state, SiteState::Building);
}

#[tokio::test]
async fn an_unmined_site_fails_after_the_window_and_is_refunded() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.reserve(&site, 1_000, 300).await;
    env.build(&site).await.unwrap();
    env.world.clock.advance(Duration::from_hours(49));
    env.run_queued_builds().await;

    assert_eq!(env.site_row(site.id).await.state, SiteState::Failed);
    assert_eq!(env.balance().await, Winston::new(1_000));
    let failed = env.events(EventKind::SitePublishFailed).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].payload["reason"], "not_confirmed");
    assert_eq!(failed[0].payload["refunded"], true);
    assert_eq!(env.queued_builds().await.len(), 0);
}

#[tokio::test]
async fn an_unpublished_site_still_settles_what_it_submitted() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.reserve(&site, 1_000, 300).await;
    env.build(&site).await.unwrap();
    env.unpublish(&site).await;
    let submission = env.world.arweave.submissions().remove(0);
    env.world.arweave.confirm(&submission, 1);
    env.run_queued_builds().await;

    let row = env.site_row(site.id).await;
    assert_eq!(row.state, SiteState::Unpublished);
    assert_eq!(row.arweave_manifest_id, None);
    assert_eq!(env.balance().await, Winston::new(700));
    assert_eq!(env.events(EventKind::SitePublished).await.len(), 0);
}

#[tokio::test]
async fn a_site_unpublished_before_its_build_is_refunded_and_sends_nothing() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.reserve(&site, 1_000, 300).await;
    env.unpublish(&site).await;
    env.build(&site).await.unwrap();
    assert_eq!(env.world.arweave.items().len(), 0);
    assert_eq!(env.balance().await, Winston::new(1_000));
}

#[tokio::test]
async fn a_folder_without_an_index_fails_and_is_refunded() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES[1..]).await;
    env.reserve(&site, 1_000, 300).await;
    env.build(&site).await.unwrap();

    assert_eq!(env.world.arweave.items().len(), 0);
    assert_eq!(env.site_row(site.id).await.state, SiteState::Failed);
    assert_eq!(env.balance().await, Winston::new(1_000));
    let failed = env.events(EventKind::SitePublishFailed).await;
    assert_eq!(failed[0].payload["reason"], "invalid_request");
}

#[tokio::test]
async fn spa_fallback_points_the_manifest_at_the_index() {
    let env = Env::new().await;
    let mut site = env.site(SiteTarget::Arweave, "app-shell", &FILES).await;
    site.spa_fallback = true;
    env.save(&site).await;
    env.build(&site).await.unwrap();
    let manifest = manifest(&env);
    let index = manifest["paths"]["index.html"]["id"].clone();
    assert_eq!(manifest["fallback"]["id"], index);
}

#[tokio::test]
async fn a_gateway_down_or_arweave_off_retries_the_build() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.world.arweave.go_down();
    assert!(env.build(&site).await.unwrap_err().retryable);
    assert_eq!(env.site_row(site.id).await.state, SiteState::Building);

    let off = Env::without_publishing().await;
    let site = off.site(SiteTarget::Arweave, "offline", &FILES).await;
    assert!(off.build(&site).await.unwrap_err().retryable);
}

#[tokio::test]
async fn a_gateway_outage_at_the_window_end_keeps_polling_without_a_refund() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.reserve(&site, 1_000, 300).await;
    env.build(&site).await.unwrap();
    let arweave = &env.world.arweave;
    arweave.go_down();
    env.world.clock.advance(Duration::from_hours(49));

    let poll = env.queued_builds().await.remove(0);
    let err = env.builder().run(&poll).await.unwrap_err();
    assert!(err.retryable, "{err}");
    assert_eq!(env.site_row(site.id).await.state, SiteState::Building);
    assert_eq!(env.balance().await, Winston::new(700));
    assert_eq!(env.events(EventKind::SitePublishFailed).await.len(), 0);

    // Mined after all: the retried poll publishes it and settles the reservation.
    arweave.come_back();
    arweave.confirm(&arweave.submissions()[0], 1);
    env.builder().run(&poll).await.unwrap();
    assert_eq!(env.site_row(site.id).await.state, SiteState::Published);
    assert_eq!(env.balance().await, Winston::new(700));
}

#[tokio::test]
async fn corrupted_content_fails_the_build_as_an_integrity_error_and_is_refunded() {
    let env = Env::new().await;
    let site = env.site(SiteTarget::Arweave, "handbook", &FILES).await;
    env.reserve(&site, 1_000, 300).await;
    env.corrupt(&site, "docs/guide.html").await;
    env.build(&site).await.unwrap();

    assert_eq!(env.world.arweave.submissions().len(), 0);
    assert_eq!(env.site_row(site.id).await.state, SiteState::Failed);
    assert_eq!(env.balance().await, Winston::new(1_000));
    let failed = env.events(EventKind::SitePublishFailed).await;
    assert_eq!(failed[0].payload["reason"], "integrity");
    assert_eq!(failed[0].payload["refunded"], true);
}
