//! Webhook subscriptions and deliveries against PostgreSQL (task 3.1): both repositories match
//! their fakes, the delivery insert is idempotent per `(subscription, event, generation)`, the
//! log pages its attempts newest first (a delivery with no attempt yet has no line), and a
//! replay (task 3.5) walks
//! the event log through the real event reader.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeSet;
use std::sync::Arc;

use rustdrive_application::auth::Caller;
use rustdrive_application::auth::TenantResolver;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{FakeAuditLog, FakeBlobStore, FakeHooks, FakeKms};
use rustdrive_application::jobs::JobHandler;
use rustdrive_application::outbox::Relationships;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::{Clock, WebhookDeliveryRepo};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::usecases::webhooks::replay::{ReplayJob, replay_webhook};
use rustdrive_application::{ErrorCode, RequestContext, Services, Settings, UnitOfWork};
use rustdrive_domain::{
    AttemptStatus, DeliveryId, DeliveryState, DisabledReason, DriveId, EventKind, EventSeq,
    KekVersion, NewEvent, NodeId, OrgId, Permission, Role, Scope, SubjectId, TargetUrl, TenantId,
    Timestamp, Webhook, WebhookAttempt, WebhookDelivery, WebhookFilter, WebhookId, WebhookStatus,
    webhook_id,
};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh, migrated database, dropped by [`TestDb::drop`].
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl TestDb {
    async fn new() -> Option<Self> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
        let name = format!(
            "rd_test_webhooks_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_webhooks_` plus digits and underscores: safe to interpolate.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let db = Database::connect_lazy(&DbSettings {
            url: format!("{base}/{name}"),
            max_connections: 4,
        })
        .unwrap();
        db.migrate().await.unwrap();
        Some(Self {
            db,
            admin_url,
            name,
        })
    }

    async fn drop(self) {
        self.db.pool().close().await;
        let mut admin = sqlx::PgConnection::connect(&self.admin_url).await.unwrap();
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}

/// Services over the database, with `alice` signed in (which provisions the tenant).
async fn services(db: &Database) -> (Services, RequestContext) {
    let kms = Arc::new(FakeKms);
    let uow = Arc::new(PgUnitOfWork::new(db));
    let services = Services {
        uow: uow.clone(),
        authz: Arc::new(PgAuthz::new(db)),
        blobs: Arc::new(FakeBlobStore::default()),
        keys: ContentKeys::new(kms.clone()),
        kms,
        audit: Arc::new(FakeAuditLog::default()),
        hooks: Arc::new(FakeHooks::default()),
        clock: Arc::new(SystemClock),
        ids: Arc::new(UuidV7Ids),
        relationships: Relationships::without_graph(uow),
        rate_limiter: Arc::new(PgRateLimiter::new(db)),
        search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    };
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: OrgId::new("acme"),
        subject: SubjectId::new("alice"),
        roles: roles.clone(),
    };
    let tenant = Provisioner::new(&services, KmsKeyId("test-master".into()))
        .resolve(&caller)
        .await
        .unwrap();
    let mut permissions = permissions_for(&roles);
    permissions.insert(Permission::ManageWebhooks);
    let alice = RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new("alice"),
        permissions,
        roles,
        scopes: BTreeSet::from([Scope::Read, Scope::Write]),
        request_id: None,
    };
    (services, alice)
}

/// Postgres keeps microseconds.
fn now() -> Timestamp {
    let at = SystemClock.now();
    at.replace_nanosecond(at.nanosecond() / 1000 * 1000)
        .unwrap()
}

fn webhook(tenant: TenantId, owner: &str, at: Timestamp) -> Webhook {
    Webhook {
        id: WebhookId::from_uuid(Uuid::now_v7()),
        tenant,
        owner: SubjectId::new(owner),
        target_url: TargetUrl::parse("https://hooks.example.com/in?x=1").unwrap(),
        filter: WebhookFilter {
            drives: vec![DriveId::from_uuid(Uuid::from_u128(1))],
            folders: vec![NodeId::from_uuid(Uuid::from_u128(2))],
            kinds: vec![EventKind::FileCreated, EventKind::FileRenamed],
            mime_types: vec!["image/*".into()],
        },
        sealed_secret: vec![1, 2, 3],
        kek_version: KekVersion::FIRST,
        status: WebhookStatus::Active,
        disabled_reason: None,
        failing_since: None,
        start_seq: EventSeq(7),
        generation: 0,
        created_at: at,
        updated_at: at,
    }
}

fn delivery(sub: &Webhook, seq: i64, generation: u32, at: Timestamp) -> WebhookDelivery {
    WebhookDelivery {
        id: DeliveryId::from_uuid(Uuid::now_v7()),
        tenant: sub.tenant,
        subscription: sub.id,
        event_seq: EventSeq(seq),
        event_kind: EventKind::FileCreated,
        node: Some(NodeId::from_uuid(Uuid::from_u128(3))),
        generation,
        webhook_id: webhook_id(sub.id, EventSeq(seq)),
        state: DeliveryState::Pending,
        attempts: 0,
        next_attempt_at: Some(at),
        created_at: at,
    }
}

fn attempt(d: &WebhookDelivery, number: u32, at: Timestamp, ok: bool) -> WebhookAttempt {
    WebhookAttempt {
        tenant: d.tenant,
        delivery: d.id,
        number,
        at,
        status: if ok {
            AttemptStatus::Succeeded
        } else {
            AttemptStatus::Failed
        },
        response_code: Some(if ok { 200 } else { 503 }),
        error_class: (!ok).then(|| "http_status".to_owned()),
    }
}

#[tokio::test]
async fn subscriptions_round_trip_page_by_owner_and_delete_with_their_deliveries() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let (services, alice) = services(&db.db).await;
    let tenant = alice.tenant;
    let at = now();
    let first = webhook(tenant, "alice", at);
    let second = webhook(tenant, "alice", at + time::Duration::seconds(1));
    let bobs = webhook(tenant, "bob", at + time::Duration::seconds(2));
    let mut tx = services.uow.begin().await.unwrap();
    for w in [&first, &second, &bobs] {
        tx.webhooks().insert(w).await.unwrap();
    }
    assert_eq!(
        tx.webhooks().get(tenant, first.id).await.unwrap(),
        Some(first.clone())
    );
    let locked = tx
        .webhooks()
        .get_for_update(tenant, first.id)
        .await
        .unwrap();
    assert_eq!(locked, Some(first.clone()));
    let other = TenantId::from_uuid(Uuid::now_v7());
    assert_eq!(tx.webhooks().get(other, first.id).await.unwrap(), None);

    let alice_id = SubjectId::new("alice");
    let page = tx
        .webhooks()
        .list(tenant, Some(&alice_id), &PageRequest::first(1))
        .await
        .unwrap();
    assert_eq!(page.items, std::slice::from_ref(&second), "newest first");
    let next = PageRequest::after(page.next.unwrap(), 1);
    let page = tx
        .webhooks()
        .list(tenant, Some(&alice_id), &next)
        .await
        .unwrap();
    assert_eq!(page.items, std::slice::from_ref(&first));
    assert_eq!(page.next, None);
    let all = tx
        .webhooks()
        .list(tenant, None, &PageRequest::first(10))
        .await;
    assert_eq!(all.unwrap().items.len(), 3);

    let mut disabled = second.clone();
    disabled.status = WebhookStatus::Disabled;
    disabled.disabled_reason = Some(DisabledReason::DeliveryFailures);
    disabled.failing_since = Some(at);
    disabled.generation = 4;
    disabled.filter = WebhookFilter::default();
    disabled.target_url = TargetUrl::parse("https://other.example.com/").unwrap();
    disabled.updated_at = at + time::Duration::seconds(9);
    assert!(tx.webhooks().update(&disabled).await.unwrap());
    let stored = tx.webhooks().get(tenant, second.id).await.unwrap();
    assert_eq!(stored, Some(disabled.clone()));
    let active: Vec<WebhookId> = tx
        .webhooks()
        .active(tenant)
        .await
        .unwrap()
        .into_iter()
        .map(|w| w.id)
        .collect();
    assert_eq!(
        BTreeSet::from_iter(active),
        BTreeSet::from([first.id, bobs.id])
    );

    let d = delivery(&first, 10, 0, at);
    assert!(tx.webhook_deliveries().insert_new(&d).await.unwrap());
    tx.webhook_deliveries()
        .record_attempt(&attempt(&d, 1, at, false))
        .await
        .unwrap();
    assert!(tx.webhooks().delete(tenant, first.id).await.unwrap());
    assert!(!tx.webhooks().delete(tenant, first.id).await.unwrap());
    let gone = tx.webhook_deliveries().get_for_update(tenant, d.id).await;
    assert_eq!(gone.unwrap(), None, "deliveries go with their subscription");
    tx.commit().await.unwrap();
    db.drop().await;
}

/// Every `(delivery, attempt number)` of the subscription's log, read one line per page, and
/// the size of each page.
async fn walk_log(
    repo: &mut dyn WebhookDeliveryRepo,
    tenant: TenantId,
    sub: WebhookId,
) -> (Vec<(DeliveryId, Option<u32>)>, Vec<usize>) {
    let mut seen = Vec::new();
    let mut page_sizes = Vec::new();
    let mut page = PageRequest::first(1);
    loop {
        let log = repo.log(tenant, sub, &page).await.unwrap();
        page_sizes.push(log.items.len());
        seen.extend(
            log.items
                .iter()
                .map(|e| (e.delivery.id, e.attempt.as_ref().map(|a| a.number))),
        );
        match log.next {
            Some(cursor) => page = PageRequest::after(cursor, 1),
            None => break,
        }
    }
    (seen, page_sizes)
}

#[tokio::test]
async fn a_delivery_is_inserted_once_per_event_and_generation_and_logged_newest_first() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let (services, alice) = services(&db.db).await;
    let tenant = alice.tenant;
    let at = now();
    let sub = webhook(tenant, "alice", at);
    let mut tx = services.uow.begin().await.unwrap();
    tx.webhooks().insert(&sub).await.unwrap();
    let repo = tx.webhook_deliveries();

    let first = delivery(&sub, 10, 0, at);
    assert!(repo.insert_new(&first).await.unwrap());
    let again = delivery(&sub, 10, 0, at);
    assert!(
        !repo.insert_new(&again).await.unwrap(),
        "ON CONFLICT DO NOTHING"
    );
    let replayed = delivery(&sub, 10, 1, at + time::Duration::seconds(5));
    assert!(
        repo.insert_new(&replayed).await.unwrap(),
        "a new generation"
    );
    let queued = delivery(&sub, 11, 0, at + time::Duration::seconds(1));
    assert!(repo.insert_new(&queued).await.unwrap());

    let failed = attempt(&first, 1, at + time::Duration::seconds(2), false);
    let succeeded = attempt(&first, 2, at + time::Duration::seconds(3), true);
    repo.record_attempt(&failed).await.unwrap();
    repo.record_attempt(&succeeded).await.unwrap();
    let mut done = repo
        .get_for_update(tenant, first.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done, first);
    done.state = DeliveryState::Delivered;
    done.attempts = 2;
    done.next_attempt_at = None;
    repo.update(&done).await.unwrap();
    assert_eq!(
        repo.get_for_update(tenant, first.id).await.unwrap(),
        Some(done.clone())
    );

    // Newest first, attempts only: the success (t+3), the failure (t+2). The replayed (t+5) and
    // queued (t+1) deliveries have no attempt yet and take no room on a page.
    let (seen, page_sizes) = walk_log(repo, tenant, sub.id).await;
    assert_eq!(seen, [(first.id, Some(2)), (first.id, Some(1))]);
    assert_eq!(page_sizes, [1, 1], "every page is full");
    let log = repo
        .log(tenant, sub.id, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(log.items[0].attempt.as_ref(), Some(&succeeded));
    assert_eq!(log.items[1].attempt.as_ref(), Some(&failed));
    assert_eq!(log.items[0].delivery, done);

    // A failure run goes on while another pending delivery has an attempt behind it.
    assert!(
        !repo.has_failing(tenant, sub.id, replayed.id).await.unwrap(),
        "a delivered delivery does not count"
    );
    let mut retrying = queued.clone();
    retrying.attempts = 1;
    repo.update(&retrying).await.unwrap();
    assert!(repo.has_failing(tenant, sub.id, replayed.id).await.unwrap());
    assert!(
        !repo.has_failing(tenant, sub.id, queued.id).await.unwrap(),
        "the delivery asking is left out"
    );

    assert_eq!(repo.abandon_open(tenant, sub.id).await.unwrap(), 2);
    let abandoned = repo
        .get_for_update(tenant, queued.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(abandoned.state, DeliveryState::Abandoned);
    assert_eq!(abandoned.next_attempt_at, None);

    let cutoff = at + time::Duration::milliseconds(1500);
    assert_eq!(repo.delete_before(cutoff, 1).await.unwrap(), 1);
    assert_eq!(repo.delete_before(cutoff, 10).await.unwrap(), 1);
    assert_eq!(repo.delete_before(cutoff, 10).await.unwrap(), 0);
    let left = repo
        .log(tenant, sub.id, &PageRequest::first(10))
        .await
        .unwrap();
    assert!(
        left.items.is_empty(),
        "the old attempts went with their deliveries"
    );
    let replay_attempt = attempt(&replayed, 1, at, true);
    repo.record_attempt(&replay_attempt).await.unwrap();
    let left = repo
        .log(tenant, sub.id, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(left.items.len(), 1, "the replayed delivery's attempt");
    let dup = repo.record_attempt(&replay_attempt).await.unwrap_err();
    assert_eq!(
        dup.code(),
        ErrorCode::Conflict,
        "one row per attempt number"
    );
    tx.rollback().await.unwrap();
    db.drop().await;
}

#[tokio::test]
async fn the_dispatch_position_starts_unset_and_is_recorded() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let uow = PgUnitOfWork::new(&db.db);
    let mut tx = uow.begin().await.unwrap();
    assert_eq!(
        tx.webhook_deliveries().dispatch_position().await.unwrap(),
        None
    );
    tx.webhook_deliveries()
        .set_dispatch_position(EventSeq(42))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = uow.begin().await.unwrap();
    let position = tx.webhook_deliveries().dispatch_position().await.unwrap();
    assert_eq!(position, Some(EventSeq(42)));
    tx.rollback().await.unwrap();
    db.drop().await;
}

async fn append(services: &Services, tenant: TenantId, kind: EventKind, mime: &str) -> EventSeq {
    let event = NewEvent::new(tenant, kind, None).field("mime_type", mime);
    let mut tx = services.uow.begin().await.unwrap();
    tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();
    let mut tx = services.uow.begin().await.unwrap();
    let seq = tx.event_reader().safe_watermark().await.unwrap();
    tx.rollback().await.unwrap();
    seq
}

#[tokio::test]
async fn a_replay_walks_the_event_log_and_enqueues_each_delivery_once() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
        return;
    };
    let (services, alice) = services(&db.db).await;
    let tenant = alice.tenant;
    let start = append(&services, tenant, EventKind::FileCreated, "image/png").await;
    let mut sub = webhook(tenant, "alice", now());
    sub.filter = WebhookFilter {
        kinds: vec![EventKind::FileCreated],
        mime_types: vec!["image/*".into()],
        ..WebhookFilter::default()
    };
    sub.start_seq = start;
    let mut tx = services.uow.begin().await.unwrap();
    tx.webhooks().insert(&sub).await.unwrap();
    tx.commit().await.unwrap();
    let png = append(&services, tenant, EventKind::FileCreated, "image/png").await;
    append(&services, tenant, EventKind::FileCreated, "text/plain").await;
    append(&services, tenant, EventKind::FileRenamed, "image/png").await;

    let replay = replay_webhook(&services, &alice, sub.id, EventSeq(0))
        .await
        .unwrap();
    assert_eq!(replay.generation, 1);
    let handler = ReplayJob::new(
        services.uow.clone(),
        services.ids.clone(),
        services.clock.clone(),
    );
    let jobs: Vec<_> = sqlx::query_as::<_, (Uuid, serde_json::Value, String)>(
        "SELECT id, payload, kind FROM jobs WHERE tenant_id = $1 ORDER BY created_at",
    )
    .bind(tenant.as_uuid())
    .fetch_all(db.db.pool())
    .await
    .unwrap();
    let replay_job = jobs.iter().find(|j| j.2 == ReplayJob::KIND).unwrap();
    let mut tx = services.uow.begin().await.unwrap();
    let claim = rustdrive_application::ports::job_queue::Claim {
        worker: "test",
        kinds: &[rustdrive_application::ports::job_queue::KindLimit {
            kind: ReplayJob::KIND.into(),
            max_running: 1,
            max_attempts: 3,
        }],
        now: SystemClock.now(),
        lease_until: SystemClock.now() + time::Duration::minutes(1),
    };
    let job = tx.jobs().claim(&claim).await.unwrap().unwrap();
    tx.commit().await.unwrap();
    assert_eq!(job.id.as_uuid(), replay_job.0);
    handler.run(&job).await.unwrap();
    handler.run(&job).await.unwrap();

    let deliveries: Vec<(i64, i32)> =
        sqlx::query_as("SELECT event_seq, generation FROM webhook_deliveries WHERE tenant_id = $1")
            .bind(tenant.as_uuid())
            .fetch_all(db.db.pool())
            .await
            .unwrap();
    assert_eq!(deliveries, [(png.0, 1)]);
    let deliver_jobs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM jobs WHERE tenant_id = $1 AND kind = 'webhook.deliver'",
    )
    .bind(tenant.as_uuid())
    .fetch_one(db.db.pool())
    .await
    .unwrap();
    assert_eq!(deliver_jobs, 1, "a rerun enqueues nothing twice");
    db.drop().await;
}
