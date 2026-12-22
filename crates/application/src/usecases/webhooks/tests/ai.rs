//! The AI events stay out of the change feed and of webhooks (AI pipeline AI16, task 2.3), also
//! when they name a file the subscriber may read: one that is delivered says nothing about
//! insights.

use rustdrive_domain::{EventKind, NewEvent, SubjectId, WebhookFilter};

use super::Env;
use crate::usecases::changes::{ListChanges, MAX_PAGE_SIZE, list_changes, start_cursor};

#[tokio::test]
async fn ai_events_reach_no_feed_or_webhook() {
    let env = Env::new().await;
    let (all, _) = env.subscribe("alice", WebhookFilter::default()).await;
    env.dispatch().await;
    let delivered = env.deliveries(&all).await.len();
    let s = &env.world.services;
    let cursor = start_cursor(s, &env.alice).await.unwrap().seq;

    let kinds = [
        EventKind::AiContentSent,
        EventKind::AiConsentChanged,
        EventKind::AiPurged,
    ];
    let mut tx = s.uow.begin().await.unwrap();
    for kind in kinds {
        let actor = Some(SubjectId::new("alice"));
        let event = NewEvent::new(env.world.tenant(), kind, actor).node(&env.root);
        tx.events().append(&event).await.unwrap();
    }
    tx.commit().await.unwrap();
    env.folder(&env.alice, &env.root, "seen").await;

    let feed = ListChanges {
        after: cursor,
        drive: None,
        limit: MAX_PAGE_SIZE,
        kinds: None,
    };
    let page = list_changes(s, &env.alice, &feed).await.unwrap();
    let shown: Vec<EventKind> = page.events.iter().map(|e| e.kind).collect();
    assert_eq!(shown, [EventKind::FileCreated], "the folder only");
    env.dispatch().await;
    let after = env.deliveries(&all).await.len();
    assert_eq!(after, delivered + 1, "the folder only");
}
