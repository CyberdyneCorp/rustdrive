//! Insights stay out of the change feed, its watch streams and webhooks (AI18, task 4.2):
//! consenting, asking, making, reading and deleting write no event the feed shows, so a stream
//! following it and a subscription to every kind get nothing.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use rustdrive_domain::{EventKind, FeedVisibility, WebhookFilter};

use super::Env;
use crate::fakes::FakeEventBus;
use crate::ports::EventBus;
use crate::usecases::ai::testing::{consent, make_insights, turn_on};
use crate::usecases::ai::{delete_insights, withdraw_consent};
use crate::usecases::changes::watch::{WatchHub, WatchItem, WatchRequest, WatchSettings};
use crate::usecases::changes::{ListChanges, MAX_PAGE_SIZE, list_changes, start_cursor};
use crate::usecases::upload::testing::upload_bytes;

#[tokio::test]
async fn insights_reach_no_feed_stream_or_webhook() {
    let mut env = Env::new().await;
    turn_on(&mut env.world.services.settings);
    let (all, _) = env.subscribe("alice", WebhookFilter::default()).await;
    let letter = upload_bytes(&env.world, &env.alice, env.root.id, "a.txt", b"Dear Ann").await;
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

    let admin = env.world.admin_ctx("admin");
    let node = letter.node.id;
    consent(s, &admin).await;
    make_insights(s, &env.alice, node, "A letter to Ann.").await;
    delete_insights(s, &env.alice, node).await.unwrap();
    withdraw_consent(s, &admin).await.unwrap();

    // Each is audited, and the feed never shows it.
    let written = env.events_after(cursor).await;
    let kinds: Vec<EventKind> = written.iter().map(|e| e.kind).collect();
    let expected = [
        EventKind::AiConsentChanged,
        EventKind::AiContentSent,
        EventKind::AiPurged,
        EventKind::AiConsentChanged,
    ];
    assert_eq!(kinds, expected);
    for event in &written {
        assert_eq!(event.kind.feed_visibility(), FeedVisibility::Hidden);
        assert!(
            !format!("{:?}", event.payload).contains("letter"),
            "no text"
        );
    }
    let feed = ListChanges {
        after: cursor,
        drive: None,
        limit: MAX_PAGE_SIZE,
        kinds: None,
    };
    for reader in [&env.alice, &admin] {
        let page = list_changes(s, reader, &feed).await.unwrap();
        assert!(page.events.is_empty(), "{:?}", page.events);
    }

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
