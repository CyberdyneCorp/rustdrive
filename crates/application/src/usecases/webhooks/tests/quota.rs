//! Quota level events by webhook (quotas Q14, task 4.8): delivered to subscriptions without a
//! drive, folder or MIME filter, re-checked at each attempt against the owner's
//! `drive.admin.quotas` (or, for a user-scope event, being the user it names).

use std::collections::BTreeSet;

use rustdrive_domain::{DeliveryState, EventKind, NewEvent, Permission, Role, WebhookFilter};

use super::{Env, states};
use crate::ports::RoleGrant;
use crate::quota::tests::support::limit;
use crate::uow::UnitOfWork;

const LEVELS: [EventKind; 3] = [
    EventKind::QuotaWarning,
    EventKind::QuotaExceeded,
    EventKind::QuotaCleared,
];

fn quota_kinds() -> WebhookFilter {
    WebhookFilter {
        kinds: LEVELS.to_vec(),
        ..WebhookFilter::default()
    }
}

/// A level event of the tenant (`subject: None`) or of one user's cap.
async fn level_event(env: &Env, kind: EventKind, subject: Option<&str>) {
    let mut event = NewEvent::new(env.world.tenant(), kind, None)
        .field("level", 80)
        .field("previousLevel", 0)
        .field("usedBytes", 81)
        .field("limitBytes", 100);
    event = match subject {
        Some(s) => event.field("scope", "user").field("subject", s),
        None => event.field("scope", "tenant").field("plan", "pro"),
    };
    let mut tx = env.world.uow.begin().await.unwrap();
    tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
}

/// `subject` as a member who may manage webhooks (an `org_permissions` grant), without
/// `drive.admin.quotas`.
fn webhook_member(env: &Env, subject: &str) {
    let grant = RoleGrant {
        roles: BTreeSet::from([Role::Member]),
        permissions: BTreeSet::from([Permission::ManageWebhooks]),
    };
    env.roles.set_grant(env.world.tenant(), subject, grant);
}

fn delivered_types(env: &Env) -> Vec<String> {
    env.egress
        .requests()
        .iter()
        .map(|r| {
            let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
            body["type"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn an_admin_receives_every_quota_level_event() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", quota_kinds()).await;
    for kind in LEVELS {
        level_event(&env, kind, None).await;
    }
    env.dispatch().await;
    env.run_queued().await;
    assert_eq!(
        delivered_types(&env),
        ["quota.warning", "quota.exceeded", "quota.cleared"]
    );
    let deliveries = env.deliveries(&sub).await;
    assert_eq!(states(&deliveries), [DeliveryState::Delivered; 3]);
    let body: serde_json::Value = serde_json::from_slice(&env.egress.requests()[0].body).unwrap();
    assert_eq!(body["data"]["fields"]["scope"], "tenant");
    assert_eq!(body["data"]["fields"]["limitBytes"], 100);
}

#[tokio::test]
async fn crossing_eighty_percent_delivers_a_signed_warning() {
    let env = Env::new().await;
    let (_, _) = env.subscribe("alice", WebhookFilter::default()).await;
    // The upload's content is 19 bytes: 19 of 23 is past 80 %.
    limit(&env.world, env.world.tenant(), 23).await;
    env.upload(&env.alice, &env.root, "a.txt", "text/plain")
        .await;
    env.dispatch().await;
    env.run_queued().await;
    let types = delivered_types(&env);
    assert!(types.contains(&"quota.warning".to_owned()), "{types:?}");
}

#[tokio::test]
async fn a_folder_filtered_subscription_receives_none() {
    let env = Env::new().await;
    let folder = WebhookFilter {
        folders: vec![env.root.id],
        ..quota_kinds()
    };
    let (sub, _) = env.subscribe("alice", folder).await;
    level_event(&env, EventKind::QuotaWarning, None).await;
    env.dispatch().await;
    assert_eq!(env.deliveries(&sub).await.len(), 0);
}

#[tokio::test]
async fn a_member_receives_only_the_user_scope_events_naming_them() {
    let env = Env::new().await;
    webhook_member(&env, "bob");
    webhook_member(&env, "carol");
    let (bob, _) = env.subscribe("bob", quota_kinds()).await;
    let (carol, _) = env.subscribe("carol", quota_kinds()).await;
    level_event(&env, EventKind::QuotaWarning, None).await;
    level_event(&env, EventKind::QuotaExceeded, Some("bob")).await;
    env.dispatch().await;
    env.run_queued().await;
    assert_eq!(
        states(&env.deliveries(&bob).await),
        [DeliveryState::SkippedUnauthorized, DeliveryState::Delivered]
    );
    assert_eq!(
        states(&env.deliveries(&carol).await),
        [DeliveryState::SkippedUnauthorized; 2]
    );
    assert_eq!(delivered_types(&env), ["quota.exceeded"]);
}

#[tokio::test]
async fn an_owner_who_lost_the_quota_permission_is_skipped_unauthorized() {
    let env = Env::new().await;
    let (sub, _) = env.subscribe("alice", quota_kinds()).await;
    level_event(&env, EventKind::QuotaExceeded, None).await;
    env.dispatch().await;
    webhook_member(&env, "alice");
    env.run_queued().await;
    assert_eq!(env.egress.requests().len(), 0);
    assert_eq!(
        states(&env.deliveries(&sub).await),
        [DeliveryState::SkippedUnauthorized]
    );
}
