//! Unpublish for every target (tasks 5.6 and 5.7).

use rustdrive_domain::{EventKind, SiteState, SiteTarget, SubjectId, Winston};

use super::*;
use crate::error::ErrorCode;
use crate::usecases::sites::ipns;
use crate::usecases::sites::unpublish::unpublish_site;

#[tokio::test]
async fn a_rustdrive_site_is_unpublished_at_once_and_audited() {
    let s = setup().await;
    let published = publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
    let alice = publisher(&s.world, "alice");
    let done = unpublish_site(&s.world.services, &alice, s.folder.id)
        .await
        .unwrap();
    assert_eq!(done.site.site.state, SiteState::Unpublished);
    assert_eq!(done.site.site.unpublished_at, Some(s.world.clock.now()));
    assert!(done.notice.contains("60 seconds"), "{}", done.notice);
    assert!(s.world.uow.state().await.jobs.jobs.is_empty());

    let events = s.world.uow.events_of(EventKind::SiteUnpublished).await;
    assert_eq!(events.len(), 1);
    let e = &events[0];
    assert!(e.audited);
    assert_eq!(e.node, Some(s.folder.id));
    assert_eq!(e.actor, Some(SubjectId::new("alice")));
    assert_eq!(e.payload["target"], "rustdrive");
    assert_eq!(
        e.payload["snapshotId"],
        published.site.current_snapshot.unwrap().to_string()
    );
    assert_eq!(e.payload["fileCount"], 2);
    assert_eq!(e.payload["url"], "https://handbook.sites.localhost");

    // A second unpublish finds no live site, and the slug is free again.
    let again = unpublish_site(&s.world.services, &alice, s.folder.id).await;
    assert_eq!(again.unwrap_err().code(), ErrorCode::NotFound);
    publish(&s, request(&s, SiteTarget::Rustdrive, "handbook")).await;
}

#[tokio::test]
async fn an_ipfs_site_enqueues_its_unpublish_job() {
    let s = setup().await;
    let published = publish(&s, request(&s, SiteTarget::Ipfs, "handbook")).await;
    let alice = publisher(&s.world, "alice");
    let done = unpublish_site(&s.world.services, &alice, s.folder.id)
        .await
        .unwrap();
    assert!(done.notice.contains("until it expires"), "{}", done.notice);
    let jobs = s.world.uow.state().await.jobs.jobs;
    let unpublish: Vec<_> = jobs
        .values()
        .filter(|j| j.kind == ipns::UNPUBLISH_KIND)
        .collect();
    assert_eq!(unpublish.len(), 1);
    assert_eq!(unpublish[0].payload["site"], published.site.id.to_string());
}

#[tokio::test]
async fn an_arweave_site_reports_that_its_content_stays() {
    let s = setup().await;
    let mut tx = s.world.uow.begin().await.unwrap();
    let now = s.world.clock.now();
    let operator = SubjectId::new("operator");
    tx.credits()
        .grant(s.world.tenant(), Winston::new(1_000_000), &operator, now)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    publish(&s, request(&s, SiteTarget::Arweave, "forever")).await;
    let alice = publisher(&s.world, "alice");
    let done = unpublish_site(&s.world.services, &alice, s.folder.id)
        .await
        .unwrap();
    assert!(
        done.notice
            .contains("remains permanently available on Arweave"),
        "{}",
        done.notice
    );
    let jobs = s.world.uow.state().await.jobs.jobs;
    assert!(jobs.values().all(|j| j.kind != ipns::UNPUBLISH_KIND));
}

#[tokio::test]
async fn unpublishing_needs_what_publishing_needs() {
    let s = shared_setup().await;
    publish(&s, request(&s, SiteTarget::Rustdrive, "team")).await;
    let bob = publisher(&s.world, "bob");
    let denied = unpublish_site(&s.world.services, &bob, s.folder.id).await;
    assert_eq!(denied.unwrap_err().code(), ErrorCode::Forbidden);
    let plain = s.world.ctx("alice");
    let denied = unpublish_site(&s.world.services, &plain, s.folder.id).await;
    assert_eq!(denied.unwrap_err().code(), ErrorCode::Forbidden);
    let stranger = publisher(&s.world, "mallory");
    let hidden = unpublish_site(&s.world.services, &stranger, s.folder.id).await;
    assert_eq!(hidden.unwrap_err().code(), ErrorCode::NotFound);
    let events = s.world.uow.events_of(EventKind::SiteUnpublished).await;
    assert_eq!(events.len(), 0);
}
