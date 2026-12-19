//! Thumbnails stay out of the change feed, its watch streams and webhooks (thumbnails TH9,
//! TH12, task 4.3): asking for one, making it, reading it and purging it write no event the
//! feed shows, so a stream following the feed and a subscription to every kind get nothing.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_domain::{EventKind, FeedVisibility, SubjectId, WebhookFilter};

use super::Env;
use crate::fakes::{FakeEventBus, FakeThumbnailRenderer};
use crate::jobs::Finished;
use crate::ports::EventBus;
use crate::usecases::changes::watch::{WatchHub, WatchItem, WatchRequest, WatchSettings};
use crate::usecases::changes::{ListChanges, MAX_PAGE_SIZE, list_changes, start_cursor};
use crate::usecases::thumbnails::testing::{PNG, run_thumbnail_jobs, turn_on};
use crate::usecases::thumbnails::{
    PURGE_BATCH, ThumbnailAnswer, purge_thumbnails, read_thumbnail, request_thumbnail,
};
use crate::usecases::upload::testing::upload_bytes;

#[tokio::test]
async fn a_thumbnail_reaches_no_feed_stream_or_webhook() {
    let mut env = Env::new().await;
    turn_on(&mut env.world);
    let (all, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let photo = upload_bytes(&env.world, &env.alice, env.root.id, "photo.png", PNG).await;
    env.dispatch().await;
    let delivered = env.deliveries(&all).await.len();
    assert!(delivered > 0, "the upload itself is delivered");
    let s = &env.world.services;
    let cursor = start_cursor(s, &env.alice).await.unwrap().seq;
    let bus = Arc::new(FakeEventBus::default());
    let hub = WatchHub::new(bus.clone(), WatchSettings::default());
    let request = WatchRequest {
        after: Some(cursor),
        ..WatchRequest::default()
    };
    let mut stream = hub
        .open(Arc::new(s.clone()), env.alice.clone(), request)
        .await
        .unwrap();

    let node = photo.node.id;
    let pending = request_thumbnail(s, &env.alice, node).await.unwrap();
    assert!(matches!(pending, ThumbnailAnswer::Pending));
    let renderer = Arc::new(FakeThumbnailRenderer::default());
    assert_eq!(
        run_thumbnail_jobs(&env.world, renderer).await,
        [Finished::Succeeded]
    );
    let ThumbnailAnswer::Ready(content) = request_thumbnail(s, &env.alice, node).await.unwrap()
    else {
        panic!("made");
    };
    read_thumbnail(s, &content).await.unwrap();
    let tenant = env.world.tenant();
    let operator = SubjectId::new("root");
    let purged = purge_thumbnails(&*s.uow, tenant, &operator, PURGE_BATCH);
    assert_eq!(purged.await.unwrap().pictures, 1);

    // Only the purge wrote an event, and the feed never shows it.
    let written = env.events_after(cursor).await;
    let kinds: Vec<EventKind> = written.iter().map(|e| e.kind).collect();
    assert_eq!(kinds, [EventKind::ThumbnailsPurged]);
    assert_eq!(
        EventKind::ThumbnailsPurged.feed_visibility(),
        FeedVisibility::Hidden
    );
    let feed = ListChanges {
        after: cursor,
        drive: None,
        limit: MAX_PAGE_SIZE,
        kinds: None,
    };
    let page = list_changes(s, &env.alice, &feed).await.unwrap();
    assert!(page.events.is_empty(), "{:?}", page.events);

    // A wake-up makes the stream read again: it finds nothing to send.
    bus.publish(written[0].seq).await.unwrap();
    let quiet = tokio::time::timeout(Duration::from_millis(600), async {
        while let Some(item) = stream.next().await {
            if let Ok(WatchItem::Change(event)) = item {
                return Some(event);
            }
        }
        None
    });
    let sent = quiet.await;
    assert!(matches!(sent, Err(_) | Ok(None)), "{sent:?}");

    env.dispatch().await;
    assert_eq!(env.deliveries(&all).await.len(), delivered, "no delivery");
}
