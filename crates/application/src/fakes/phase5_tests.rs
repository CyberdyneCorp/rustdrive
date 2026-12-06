//! Port tests of the phase-5 repositories on their fakes: the behavior the Postgres adapters
//! of wave 2 must match.

use rustdrive_domain::{
    AttemptStatus, DeliveryId, DeliveryState, EgressAllowlist, EventKind, EventSeq,
    HookComponentId, HookName, HookRunId, HookRunRecord, HookTrigger, KekVersion, RunOutcome,
    SubjectId, TargetUrl, Webhook, WebhookAttempt, WebhookDelivery, WebhookFilter, WebhookId,
    WebhookStatus, webhook_id,
};
use uuid::Uuid;

use super::FakeWorld;
use crate::error::ErrorCode;
use crate::ports::{Clock, PageRequest};
use crate::uow::{Tx, UnitOfWork};

fn webhook(world: &FakeWorld, n: u128, owner: &str) -> Webhook {
    let at = world.clock.now();
    Webhook {
        id: WebhookId::from_uuid(Uuid::from_u128(n)),
        tenant: world.tenant(),
        owner: SubjectId::new(owner),
        target_url: TargetUrl::parse("https://hooks.example.com/in").unwrap(),
        filter: WebhookFilter::default(),
        sealed_secret: vec![1, 2, 3],
        kek_version: KekVersion::FIRST,
        status: WebhookStatus::Active,
        disabled_reason: None,
        failing_since: None,
        start_seq: EventSeq(0),
        generation: 0,
        created_at: at,
        updated_at: at,
    }
}

fn delivery(world: &FakeWorld, sub: &Webhook, n: u128, seq: i64) -> WebhookDelivery {
    WebhookDelivery {
        id: DeliveryId::from_uuid(Uuid::from_u128(n)),
        tenant: world.tenant(),
        subscription: sub.id,
        event_seq: EventSeq(seq),
        event_kind: EventKind::FileCreated,
        node: None,
        generation: 0,
        webhook_id: webhook_id(sub.id, EventSeq(seq)),
        state: DeliveryState::Pending,
        attempts: 0,
        next_attempt_at: Some(world.clock.now()),
        created_at: world.clock.now(),
    }
}

async fn tx(world: &FakeWorld) -> Box<dyn Tx> {
    world.uow.begin().await.unwrap()
}

#[tokio::test]
async fn webhooks_are_listed_by_owner_and_deleted_with_their_deliveries() {
    let world = FakeWorld::new();
    let (a, b) = (webhook(&world, 1, "alice"), webhook(&world, 2, "bob"));
    let mut tx = tx(&world).await;
    tx.webhooks().insert(&a).await.unwrap();
    tx.webhooks().insert(&b).await.unwrap();
    assert!(
        tx.webhook_deliveries()
            .insert_new(&delivery(&world, &a, 10, 5))
            .await
            .unwrap()
    );
    let page = PageRequest::first(10);
    let alice = SubjectId::new("alice");
    let mine = tx
        .webhooks()
        .list(world.tenant(), Some(&alice), &page)
        .await;
    assert_eq!(mine.unwrap().items, std::slice::from_ref(&a));
    let all = tx.webhooks().list(world.tenant(), None, &page).await;
    assert_eq!(all.unwrap().items.len(), 2);
    let other = tx.webhooks().get(world.other_tenant(), a.id).await.unwrap();
    assert_eq!(other, None, "another tenant's ID is unknown");

    let mut disabled = b.clone();
    disabled.status = WebhookStatus::Disabled;
    assert!(tx.webhooks().update(&disabled).await.unwrap());
    assert_eq!(
        tx.webhooks().active(world.tenant()).await.unwrap(),
        std::slice::from_ref(&a)
    );
    assert!(tx.webhooks().delete(world.tenant(), a.id).await.unwrap());
    assert!(!tx.webhooks().delete(world.tenant(), a.id).await.unwrap());
    let log = tx
        .webhook_deliveries()
        .log(world.tenant(), a.id, &page)
        .await;
    assert_eq!(
        log.unwrap().items,
        [],
        "deliveries go with their subscription"
    );
}

#[tokio::test]
async fn a_delivery_is_inserted_once_per_event_and_generation() {
    let world = FakeWorld::new();
    let sub = webhook(&world, 1, "alice");
    let mut tx = tx(&world).await;
    tx.webhooks().insert(&sub).await.unwrap();
    let first = delivery(&world, &sub, 10, 5);
    assert!(tx.webhook_deliveries().insert_new(&first).await.unwrap());
    let again = delivery(&world, &sub, 11, 5);
    assert!(!tx.webhook_deliveries().insert_new(&again).await.unwrap());
    let replayed = WebhookDelivery {
        generation: 1,
        ..delivery(&world, &sub, 12, 5)
    };
    assert!(tx.webhook_deliveries().insert_new(&replayed).await.unwrap());

    let attempt = WebhookAttempt {
        tenant: world.tenant(),
        delivery: first.id,
        number: 1,
        at: world.clock.now(),
        status: AttemptStatus::Failed,
        response_code: Some(500),
        error_class: Some("http_status".into()),
    };
    tx.webhook_deliveries()
        .record_attempt(&attempt)
        .await
        .unwrap();
    let page = PageRequest::first(10);
    let log = tx.webhook_deliveries().log(world.tenant(), sub.id, &page);
    let log = log.await.unwrap().items;
    assert_eq!(
        log.len(),
        1,
        "one entry per attempt; the queued delivery has none"
    );
    assert_eq!(log[0].attempt, Some(attempt.clone()));

    let abandoned = tx.webhook_deliveries().abandon_open(world.tenant(), sub.id);
    assert_eq!(abandoned.await.unwrap(), 2);
    let stored = tx
        .webhook_deliveries()
        .get_for_update(world.tenant(), first.id);
    assert_eq!(
        stored.await.unwrap().unwrap().state,
        DeliveryState::Abandoned
    );
}

#[tokio::test]
async fn the_dispatch_position_and_retention_are_global() {
    let world = FakeWorld::new();
    let sub = webhook(&world, 1, "alice");
    let mut tx = tx(&world).await;
    assert_eq!(
        tx.webhook_deliveries().dispatch_position().await.unwrap(),
        None
    );
    tx.webhook_deliveries()
        .set_dispatch_position(EventSeq(42))
        .await
        .unwrap();
    let position = tx.webhook_deliveries().dispatch_position().await.unwrap();
    assert_eq!(position, Some(EventSeq(42)));
    tx.webhooks().insert(&sub).await.unwrap();
    tx.webhook_deliveries()
        .insert_new(&delivery(&world, &sub, 10, 1))
        .await
        .unwrap();
    tx.webhook_deliveries()
        .insert_new(&delivery(&world, &sub, 11, 2))
        .await
        .unwrap();
    let later = world.clock.now() + time::Duration::seconds(1);
    assert_eq!(
        tx.webhook_deliveries()
            .delete_before(later, 1)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        tx.webhook_deliveries()
            .delete_before(later, 10)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn components_number_their_versions_per_name_and_keep_their_bytes() {
    let world = FakeWorld::new();
    let binding = world.bind_hook("scanner", HookTrigger::PreCommit).await;
    let mut tx = tx(&world).await;
    let name = HookName::parse("scanner").unwrap();
    assert_eq!(
        tx.hook_components()
            .next_version(world.tenant(), &name)
            .await
            .unwrap(),
        2
    );
    let stored = tx
        .hook_components()
        .get(world.tenant(), binding.component)
        .await;
    let mut v2 = stored.unwrap().unwrap();
    v2.id = HookComponentId::from_uuid(Uuid::from_u128(99));
    v2.version = 2;
    tx.hook_components().insert(&v2, b"\0asm").await.unwrap();
    let wasm = tx
        .hook_components()
        .wasm(world.tenant(), v2.id)
        .await
        .unwrap();
    assert_eq!(wasm.as_deref(), Some(&b"\0asm"[..]));
    v2.id = HookComponentId::from_uuid(Uuid::from_u128(100));
    let err = tx.hook_components().insert(&v2, b"").await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict, "the version is taken");
    let page = tx
        .hook_components()
        .list(world.tenant(), &PageRequest::first(10))
        .await;
    let versions: Vec<u32> = page.unwrap().items.iter().map(|c| c.version).collect();
    assert_eq!(versions, [1, 2]);
}

#[tokio::test]
async fn enabled_bindings_come_in_priority_order_with_their_component() {
    let world = FakeWorld::new();
    let low = world.bind_hook("low", HookTrigger::PreCommit).await;
    let mut high = world.bind_hook("high", HookTrigger::PreCommit).await;
    let post = world.bind_hook("post", HookTrigger::PostCommit).await;
    let mut tx = tx(&world).await;
    high.priority = -5;
    assert!(tx.hook_bindings().update(&high).await.unwrap());
    let bound = tx
        .hook_bindings()
        .enabled(world.tenant(), HookTrigger::PreCommit)
        .await;
    let names: Vec<String> = bound
        .unwrap()
        .iter()
        .map(|h| h.component.name.as_str().to_owned())
        .collect();
    assert_eq!(names, ["high", "low"]);

    let mut disabled = post.clone();
    disabled.enabled = false;
    tx.hook_bindings().update(&disabled).await.unwrap();
    let any = tx
        .hook_bindings()
        .any_enabled(world.tenant(), HookTrigger::PostCommit);
    assert!(!any.await.unwrap());
    let other = tx
        .hook_bindings()
        .any_enabled(world.other_tenant(), HookTrigger::PreCommit);
    assert!(!other.await.unwrap());
    assert!(
        tx.hook_bindings()
            .delete(world.tenant(), low.id)
            .await
            .unwrap()
    );
    let left = tx
        .hook_bindings()
        .list(world.tenant(), &PageRequest::first(10))
        .await;
    assert_eq!(left.unwrap().items.len(), 2);
}

#[tokio::test]
async fn completed_runs_are_found_per_version_and_binding() {
    let world = FakeWorld::new();
    let binding = world.bind_hook("indexer", HookTrigger::PostCommit).await;
    let version = rustdrive_domain::VersionId::from_uuid(Uuid::from_u128(7));
    let run = HookRunRecord {
        id: HookRunId::from_uuid(Uuid::from_u128(1)),
        tenant: world.tenant(),
        binding: Some(binding.id),
        component: binding.component,
        trigger: HookTrigger::PostCommit,
        node: None,
        version: Some(version),
        outcome: RunOutcome::Completed,
        reason: None,
        fuel: 10,
        duration_ms: 3,
        error: None,
        at: world.clock.now(),
    };
    let mut tx = tx(&world).await;
    let done = tx
        .hook_runs()
        .completed(world.tenant(), version, binding.id)
        .await;
    assert!(!done.unwrap());
    tx.hook_runs().insert(&run).await.unwrap();
    let done = tx
        .hook_runs()
        .completed(world.tenant(), version, binding.id)
        .await;
    assert!(done.unwrap());
    let page = PageRequest::first(10);
    let runs = tx
        .hook_runs()
        .list(world.tenant(), binding.component, &page)
        .await;
    assert_eq!(runs.unwrap().items, [run]);
    let later = world.clock.now() + time::Duration::seconds(1);
    assert_eq!(tx.hook_runs().delete_before(later, 10).await.unwrap(), 1);
}

#[tokio::test]
async fn an_unset_allowlist_allows_every_public_host() {
    let world = FakeWorld::new();
    let mut tx = tx(&world).await;
    let unset = tx
        .egress_settings()
        .allowlist(world.tenant())
        .await
        .unwrap();
    assert_eq!(unset, EgressAllowlist::any());
    let only = EgressAllowlist::parse(Some(&["*.example.com".to_owned()])).unwrap();
    let by = SubjectId::new("admin");
    let at = world.clock.now();
    tx.egress_settings()
        .set_allowlist(world.tenant(), &only, &by, at)
        .await
        .unwrap();
    assert_eq!(
        tx.egress_settings()
            .allowlist(world.tenant())
            .await
            .unwrap(),
        only
    );
    let other = tx.egress_settings().allowlist(world.other_tenant()).await;
    assert_eq!(other.unwrap(), EgressAllowlist::any());
}
