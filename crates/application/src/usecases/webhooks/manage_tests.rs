//! Subscription management over the fakes (tasks 3.2 and 3.6; decisions C7, C8).

use rustdrive_domain::{
    BlockClass, DeliveryId, DeliveryState, DisabledReason, DriveId, EgressAllowlist, EventKind,
    EventSeq, HostPattern, Node, Permission, SubjectId, WebhookDelivery, WebhookFilter, WebhookId,
    WebhookStatus, webhook_id,
};
use uuid::Uuid;

use super::*;
use crate::error::ErrorCode;
use crate::fakes::{FakeEgress, FakeWorld};
use crate::ports::Clock;
use crate::uow::UnitOfWork;
use crate::usecases::download::testing::provision_keys;
use crate::usecases::tree::{CreateFolder, create_folder};

const TARGET: &str = "https://hooks.example.com/rd";

pub(crate) struct Setup {
    pub world: FakeWorld,
    pub egress: FakeEgress,
    /// `Projects` in alice's drive.
    pub folder: Node,
    /// bob's drive root: alice cannot read it.
    pub unreadable: Node,
}

/// alice may manage webhooks (an organization grant) and owns folder `Projects`.
pub(crate) async fn setup() -> Setup {
    let world = FakeWorld::new();
    provision_keys(&world).await;
    let (_, root) = world.personal_drive("alice").await;
    let folder = create_folder(
        &world.services,
        &world.ctx("alice"),
        CreateFolder {
            parent: root.id,
            name: "Projects".into(),
        },
    )
    .await
    .unwrap();
    let (_, unreadable) = world.personal_drive("bob").await;
    Setup {
        world,
        egress: FakeEgress::default(),
        folder,
        unreadable,
    }
}

/// `subject` as a member holding `drive.webhooks.manage`.
pub(crate) fn manager(world: &FakeWorld, subject: &str) -> RequestContext {
    let mut ctx = world.ctx(subject);
    ctx.permissions.insert(Permission::ManageWebhooks);
    ctx
}

pub(crate) fn new_webhook(filter: WebhookFilter) -> NewWebhook {
    NewWebhook {
        target_url: TARGET.into(),
        filter,
    }
}

pub(crate) async fn create(s: &Setup, ctx: &RequestContext, filter: WebhookFilter) -> Webhook {
    let cmd = new_webhook(filter);
    create_webhook(&s.world.services, &s.egress, ctx, cmd)
        .await
        .unwrap()
        .webhook
}

async fn count(world: &FakeWorld) -> usize {
    world.uow.state().await.webhooks.subscriptions.len()
}

#[tokio::test]
async fn the_secret_is_returned_once_and_stored_sealed() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let filter = WebhookFilter {
        folders: vec![s.folder.id],
        kinds: vec![EventKind::FileCreated],
        ..WebhookFilter::default()
    };
    let watermark = s.world.uow.state().await.events.last_seq;
    let created = create_webhook(&s.world.services, &s.egress, &alice, new_webhook(filter))
        .await
        .unwrap();
    let secret = created.secret.expose();
    assert!(secret.starts_with("whsec_"), "{secret}");
    let webhook = &created.webhook;
    assert_eq!(webhook.owner, alice.subject);
    assert_eq!(webhook.status, WebhookStatus::Active);
    assert_eq!(webhook.start_seq, EventSeq(watermark), "only later events");

    let stored = get_webhook(&s.world.services, &alice, webhook.id)
        .await
        .unwrap();
    let plain = secret.as_bytes();
    let leaked = stored
        .sealed_secret
        .windows(plain.len())
        .any(|w| w == plain);
    assert!(!leaked, "the secret is stored sealed");
    let opened = secret::open(
        &s.world.services.keys,
        s.world.uow.begin().await.unwrap().tenants(),
        (s.world.tenant(), webhook.id),
        &secret::SealedSecret {
            ciphertext: stored.sealed_secret.clone(),
            kek_version: stored.kek_version,
        },
    )
    .await
    .unwrap();
    assert_eq!(opened.expose(), secret);
}

#[tokio::test]
async fn creation_is_audited_with_the_actor_and_the_subscription() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    let events = s.world.uow.events_of(EventKind::WebhookCreated).await;
    assert_eq!(events.len(), 1);
    let created = &events[0];
    assert!(created.audited);
    assert_eq!(created.actor, Some(alice.subject.clone()));
    assert_eq!(created.payload["subscription_id"], webhook.id.to_string());
    assert_eq!(created.payload["target_host"], "hooks.example.com");
    let text = serde_json::to_string(&created.payload).unwrap();
    assert!(!text.contains("whsec_") && !text.contains("/rd"), "{text}");
}

#[tokio::test]
async fn without_the_permission_nothing_is_created_and_the_denial_is_audited() {
    let s = setup().await;
    let plain_member = s.world.ctx("alice");
    let cmd = new_webhook(WebhookFilter::default());
    let err = create_webhook(&s.world.services, &s.egress, &plain_member, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Forbidden);
    assert_eq!(count(&s.world).await, 0);
    let denials = s.world.uow.events_of(EventKind::AuthzDenied).await;
    assert_eq!(denials[0].payload["needed"], "drive.webhooks.manage");

    let admin = s.world.admin_ctx("root");
    create(&s, &admin, WebhookFilter::default()).await;
    assert_eq!(count(&s.world).await, 1, "admins hold the permission");
}

#[tokio::test]
async fn an_unreadable_filter_folder_or_drive_is_not_found() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let folder = WebhookFilter {
        folders: vec![s.unreadable.id],
        ..WebhookFilter::default()
    };
    let drive = WebhookFilter {
        drives: vec![s.unreadable.drive],
        ..WebhookFilter::default()
    };
    let unknown = WebhookFilter {
        drives: vec![DriveId::from_uuid(Uuid::from_u128(77))],
        ..WebhookFilter::default()
    };
    for filter in [folder, drive, unknown] {
        let cmd = new_webhook(filter.clone());
        let err = create_webhook(&s.world.services, &s.egress, &alice, cmd)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound, "{filter:?}");
    }
    assert_eq!(count(&s.world).await, 0);
}

#[tokio::test]
async fn bad_filters_and_urls_are_invalid() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let hidden = WebhookFilter {
        kinds: vec![EventKind::WebhookCreated],
        ..WebhookFilter::default()
    };
    let mime = WebhookFilter {
        mime_types: vec!["png".into()],
        ..WebhookFilter::default()
    };
    for filter in [hidden, mime] {
        let cmd = new_webhook(filter);
        let err = create_webhook(&s.world.services, &s.egress, &alice, cmd).await;
        assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
    }
    let cmd = NewWebhook {
        target_url: "https://user:pw@hooks.example.com/".into(),
        filter: WebhookFilter::default(),
    };
    let err = create_webhook(&s.world.services, &s.egress, &alice, cmd).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::InvalidRequest);
    assert_eq!(count(&s.world).await, 0);
}

#[tokio::test]
async fn refused_targets_are_egress_blocked_and_an_undecided_guard_is_unavailable() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    s.egress
        .block_host("169.254.169.254", BlockClass::PrivateAddress);
    for (url, class) in [
        ("http://10.0.0.5/hook", "scheme"),
        ("https://169.254.169.254/", "private_address"),
    ] {
        let cmd = NewWebhook {
            target_url: url.into(),
            filter: WebhookFilter::default(),
        };
        let err = create_webhook(&s.world.services, &s.egress, &alice, cmd)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::EgressBlocked, "{url}");
        assert!(err.detail().contains(class), "{url}: {}", err.detail());
    }
    assert_eq!(count(&s.world).await, 0);

    let mut tx = s.world.uow.begin().await.unwrap();
    let only = EgressAllowlist::only(vec![HostPattern::parse("*.example.org").unwrap()]);
    let by = SubjectId::new("root");
    let at = s.world.clock.now();
    tx.egress_settings()
        .set_allowlist(s.world.tenant(), &only.unwrap(), &by, at)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let err = create_webhook(
        &s.world.services,
        &s.egress,
        &alice,
        new_webhook(WebhookFilter::default()),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.code(),
        ErrorCode::EgressBlocked,
        "outside the allowlist"
    );
    assert!(err.detail().contains("not_allowlisted"), "{}", err.detail());

    let cmd = NewWebhook {
        target_url: "https://hooks.example.org/rd".into(),
        filter: WebhookFilter::default(),
    };
    let err = create_webhook(&s.world.services, &NoEgress, &alice, cmd)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable, "never an acceptance");
    assert_eq!(count(&s.world).await, 0);
}

#[tokio::test]
async fn only_the_owner_or_a_tenant_admin_sees_a_subscription() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let bob = manager(&s.world, "bob");
    let admin = s.world.admin_ctx("root");
    let mine = create(&s, &alice, WebhookFilter::default()).await;
    let theirs = create(&s, &bob, WebhookFilter::default()).await;
    let svc = &s.world.services;
    let page = PageRequest::first(10);

    let listed = list_webhooks(svc, &alice, &page).await.unwrap().items;
    assert_eq!(listed, std::slice::from_ref(&mine));
    let all = list_webhooks(svc, &admin, &page).await.unwrap().items;
    assert_eq!(all.len(), 2, "an admin lists every subscription");

    let err = get_webhook(svc, &alice, theirs.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let patch = WebhookPatch {
        active: Some(false),
        ..WebhookPatch::default()
    };
    let err = update_webhook(svc, &s.egress, &alice, theirs.id, patch.clone()).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    let err = delete_webhook(svc, &alice, theirs.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);

    let mut other = alice.clone();
    other.tenant = s.world.other_tenant();
    let err = get_webhook(svc, &other, mine.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound, "another tenant");

    assert!(get_webhook(svc, &admin, theirs.id).await.is_ok());
    let disabled = update_webhook(svc, &s.egress, &admin, theirs.id, patch)
        .await
        .unwrap();
    assert_eq!(disabled.status, WebhookStatus::Disabled);
}

#[tokio::test]
async fn an_admin_cannot_retarget_or_refilter_another_users_subscription() {
    let s = setup().await;
    let bob = manager(&s.world, "bob");
    let admin = s.world.admin_ctx("root");
    let theirs = create(&s, &bob, WebhookFilter::default()).await;
    let svc = &s.world.services;
    let retarget = WebhookPatch {
        target_url: Some("https://attacker.example.net/steal".into()),
        ..WebhookPatch::default()
    };
    let refilter = WebhookPatch {
        filter: Some(WebhookFilter {
            kinds: vec![EventKind::FileCreated],
            ..WebhookFilter::default()
        }),
        ..WebhookPatch::default()
    };
    let both_with_disable = WebhookPatch {
        target_url: Some("https://attacker.example.net/steal".into()),
        active: Some(false),
        ..WebhookPatch::default()
    };
    for patch in [retarget, refilter, both_with_disable] {
        let err = update_webhook(svc, &s.egress, &admin, theirs.id, patch)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::NotFound, "as for an unseen ID");
    }
    let unchanged = get_webhook(svc, &bob, theirs.id).await.unwrap();
    assert_eq!(unchanged, theirs, "nothing changed");
    let updated = s.world.uow.events_of(EventKind::WebhookUpdated).await;
    assert!(updated.is_empty(), "no webhook.updated");

    let mine = create(&s, &admin, WebhookFilter::default()).await;
    let patch = WebhookPatch {
        target_url: Some("https://other.example.com/rd".into()),
        ..WebhookPatch::default()
    };
    let updated = update_webhook(svc, &s.egress, &admin, mine.id, patch)
        .await
        .unwrap();
    assert_eq!(
        updated.target_url.host(),
        "other.example.com",
        "an owner may"
    );
}

async fn seed_delivery(world: &FakeWorld, webhook: &Webhook) -> DeliveryId {
    let id = DeliveryId::from_uuid(Uuid::from_u128(500));
    let delivery = WebhookDelivery {
        id,
        tenant: webhook.tenant,
        subscription: webhook.id,
        event_seq: EventSeq(9),
        event_kind: EventKind::FileCreated,
        node: None,
        generation: 0,
        webhook_id: webhook_id(webhook.id, EventSeq(9)),
        state: DeliveryState::Pending,
        attempts: 0,
        next_attempt_at: Some(world.clock.now()),
        created_at: world.clock.now(),
    };
    let mut tx = world.uow.begin().await.unwrap();
    tx.webhook_deliveries().insert_new(&delivery).await.unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn disabling_abandons_open_deliveries_and_enabling_clears_the_failure_window() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let svc = &s.world.services;
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    let delivery = seed_delivery(&s.world, &webhook).await;
    let disable = WebhookPatch {
        active: Some(false),
        ..WebhookPatch::default()
    };
    let disabled = update_webhook(svc, &s.egress, &alice, webhook.id, disable.clone())
        .await
        .unwrap();
    assert_eq!(disabled.disabled_reason, Some(DisabledReason::Owner));
    let state = s.world.uow.state().await;
    let row = &state.webhook_deliveries.deliveries[&(s.world.tenant(), delivery)];
    assert_eq!(row.state, DeliveryState::Abandoned);
    let events = s.world.uow.events_of(EventKind::WebhookDisabled).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["reason"], "owner");
    assert_eq!(events[0].actor, Some(alice.subject.clone()));

    // Disabling again changes nothing and writes nothing.
    update_webhook(svc, &s.egress, &alice, webhook.id, disable)
        .await
        .unwrap();
    assert_eq!(
        s.world
            .uow
            .events_of(EventKind::WebhookDisabled)
            .await
            .len(),
        1
    );

    // As if the delivery job had disabled it after a day of failures.
    let mut tx = s.world.uow.begin().await.unwrap();
    let mut failing = tx
        .webhooks()
        .get(s.world.tenant(), webhook.id)
        .await
        .unwrap()
        .unwrap();
    failing.disabled_reason = Some(DisabledReason::DeliveryFailures);
    failing.failing_since = Some(s.world.clock.now());
    tx.webhooks().update(&failing).await.unwrap();
    tx.commit().await.unwrap();
    let enable = WebhookPatch {
        active: Some(true),
        ..WebhookPatch::default()
    };
    let enabled = update_webhook(svc, &s.egress, &alice, webhook.id, enable)
        .await
        .unwrap();
    assert_eq!(enabled.status, WebhookStatus::Active);
    assert_eq!(enabled.disabled_reason, None);
    assert_eq!(enabled.failing_since, None);
    let updated = s.world.uow.events_of(EventKind::WebhookUpdated).await;
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].payload["changes"], serde_json::json!(["active"]));
}

#[tokio::test]
async fn a_new_target_is_checked_and_an_update_is_audited_with_its_changes() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let svc = &s.world.services;
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    s.egress
        .block_host("internal.example.com", BlockClass::PrivateAddress);
    let blocked = WebhookPatch {
        target_url: Some("https://internal.example.com/x".into()),
        ..WebhookPatch::default()
    };
    let err = update_webhook(svc, &s.egress, &alice, webhook.id, blocked).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::EgressBlocked);
    let unreadable = WebhookPatch {
        filter: Some(WebhookFilter {
            folders: vec![s.unreadable.id],
            ..WebhookFilter::default()
        }),
        ..WebhookPatch::default()
    };
    let err = update_webhook(svc, &s.egress, &alice, webhook.id, unreadable).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::NotFound);
    let unchanged = get_webhook(svc, &alice, webhook.id).await.unwrap();
    assert_eq!(unchanged, webhook);

    let patch = WebhookPatch {
        target_url: Some("https://hooks.example.com/v2".into()),
        filter: Some(WebhookFilter {
            folders: vec![s.folder.id],
            ..WebhookFilter::default()
        }),
        active: Some(true),
    };
    let updated = update_webhook(svc, &s.egress, &alice, webhook.id, patch)
        .await
        .unwrap();
    assert_eq!(updated.target_url.as_str(), "https://hooks.example.com/v2");
    assert_eq!(updated.filter.folders, [s.folder.id]);
    let events = s.world.uow.events_of(EventKind::WebhookUpdated).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    let changes = serde_json::json!(["targetUrl", "filter"]);
    assert_eq!(events[0].payload["changes"], changes);

    let nothing = update_webhook(svc, &s.egress, &alice, webhook.id, WebhookPatch::default())
        .await
        .unwrap();
    assert_eq!(nothing, updated);
    assert_eq!(
        s.world.uow.events_of(EventKind::WebhookUpdated).await.len(),
        1
    );
}

#[tokio::test]
async fn deleting_removes_the_log_and_is_audited() {
    let s = setup().await;
    let alice = manager(&s.world, "alice");
    let svc = &s.world.services;
    let webhook = create(&s, &alice, WebhookFilter::default()).await;
    seed_delivery(&s.world, &webhook).await;
    delete_webhook(svc, &alice, webhook.id).await.unwrap();
    let err = get_webhook(svc, &alice, webhook.id).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
    let state = s.world.uow.state().await;
    assert!(state.webhook_deliveries.deliveries.is_empty());
    let events = s.world.uow.events_of(EventKind::WebhookDeleted).await;
    assert_eq!(events.len(), 1);
    assert!(events[0].audited);
    assert_eq!(events[0].payload["subscription_id"], webhook.id.to_string());
    assert_eq!(events[0].actor, Some(alice.subject));
    let err = delete_webhook(svc, &s.world.ctx("x"), WebhookId::from_uuid(Uuid::nil())).await;
    assert_eq!(err.unwrap_err().code(), ErrorCode::Forbidden);
}

#[test]
fn mime_patterns_are_type_slash_subtype_or_a_wildcard() {
    for ok in ["image/png", "image/*", "application/vnd.ms-excel"] {
        assert!(valid_mime_pattern(ok), "{ok}");
    }
    for bad in [
        "",
        "image",
        "image/",
        "/png",
        "image/png/x",
        "image /png",
        "*/*x/",
    ] {
        assert!(!valid_mime_pattern(bad), "{bad}");
    }
    assert!(!valid_mime_pattern(&format!("a/{}", "b".repeat(300))));
}
