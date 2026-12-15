//! The `webhooks.dispatch` singleton over Postgres (task 3.3): a dispatcher killed mid-batch,
//! restarted, or run again from an older position enqueues exactly one `webhook.deliver` job
//! per delivery.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::UnitOfWork;
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::event_reader::EventQuery;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::usecases::webhooks::dispatch::{Dispatcher, new_delivery};
use rustdrive_domain::{
    DeliveryId, DriveId, EventKind, EventSeq, NewEvent, TenantId, WebhookDelivery,
};
use rustdrive_postgres::{Database, DbSettings, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// A fresh, migrated database, and its name and the admin URL to drop it with.
async fn fresh_db() -> Option<(Database, String, String)> {
    // Tests run in parallel and the clock may tick in microseconds, so a counter keeps two
    // databases created in the same tick apart.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_dispatch_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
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
    Some((db, name, admin_url))
}

async fn drop_db(db: Database, name: &str, admin_url: &str) {
    db.pool().close().await;
    let mut admin = sqlx::PgConnection::connect(admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {name} WITH (FORCE)"
    )))
    .execute(&mut admin)
    .await
    .unwrap();
}

async fn seed_tenant(db: &Database) -> TenantId {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-dispatch', 'Org', 'disp', 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

/// An active subscription to every event after `start_seq`.
async fn seed_subscription(db: &Database, tenant: TenantId, start_seq: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO webhook_subscriptions
             (tenant_id, id, owner_id, target_url, secret_sealed, kek_version, start_seq)
         VALUES ($1, $2, 'alice', 'https://hooks.example.com/rd', '\\x00', 1, $3)",
    )
    .bind(tenant.as_uuid())
    .bind(id)
    .bind(start_seq)
    .execute(db.pool())
    .await
    .unwrap();
    id
}

async fn count(db: &Database, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(db.pool()).await.unwrap()
}

fn dispatcher(uow: &Arc<PgUnitOfWork>) -> Dispatcher {
    Dispatcher::new(
        uow.clone(),
        Arc::new(SystemClock),
        Arc::new(UuidV7Ids),
        Duration::from_secs(1),
    )
}

async fn dispatch_all(dispatcher: &Dispatcher) {
    while !dispatcher.dispatch_batch().await.unwrap() {}
}

/// Starts a batch, waits until it has inserted its deliveries and jobs and blocks on the
/// position row (held locked by another transaction), then kills it: its transaction never
/// commits.
async fn kill_mid_batch(db: &Database, uow: &Arc<PgUnitOfWork>) {
    let mut holder = db.pool().begin().await.unwrap();
    sqlx::query("SELECT after_seq FROM webhook_dispatch_state FOR UPDATE")
        .execute(&mut *holder)
        .await
        .unwrap();
    let killed = dispatcher(uow);
    let task = tokio::spawn(async move { killed.dispatch_batch().await });
    let mut waited = Duration::ZERO;
    while count(
        db,
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND wait_event_type = 'Lock'
           AND query LIKE '%webhook_dispatch_state%'",
    )
    .await
        == 0
    {
        assert!(!task.is_finished(), "the batch ended before it blocked");
        assert!(waited < Duration::from_secs(10), "the batch never blocked");
        tokio::time::sleep(Duration::from_millis(10)).await;
        waited += Duration::from_millis(10);
    }
    task.abort();
    let _ = task.await;
    holder.rollback().await.unwrap();
}

#[tokio::test]
async fn a_killed_or_rewound_dispatcher_enqueues_each_job_once() {
    let Some((db, name, admin_url)) = fresh_db().await else {
        return;
    };
    let uow = Arc::new(PgUnitOfWork::new(&db));
    let first = dispatcher(&uow).dispatch_batch().await;
    assert!(first.unwrap(), "the first run starts at the watermark");
    let tenant = seed_tenant(&db).await;
    let start = count(&db, "SELECT COALESCE(max(seq), 0) FROM events").await;
    seed_subscription(&db, tenant, start).await;
    let events = 40;
    let mut tx = uow.begin().await.unwrap();
    for n in 0..events {
        let event = NewEvent::new(tenant, EventKind::FileRenamed, None)
            .drive(DriveId::from_uuid(Uuid::from_u128(1)))
            .node_id(rustdrive_domain::NodeId::from_uuid(Uuid::from_u128(n + 10)))
            .change("name", "a", "b");
        tx.events().append(&event).await.unwrap();
    }
    tx.commit().await.unwrap();

    let position = "SELECT after_seq FROM webhook_dispatch_state";
    let before = count(&db, position).await;
    kill_mid_batch(&db, &uow).await;
    assert_eq!(
        count(&db, position).await,
        before,
        "the killed batch did not advance the position"
    );
    assert_eq!(
        count(&db, "SELECT count(*) FROM webhook_deliveries").await,
        0
    );
    // Restarted.
    dispatch_all(&dispatcher(&uow)).await;
    // Rewound, as by a second leader that read an older position.
    sqlx::query("UPDATE webhook_dispatch_state SET after_seq = $1")
        .bind(start)
        .execute(db.pool())
        .await
        .unwrap();
    dispatch_all(&dispatcher(&uow)).await;

    let deliveries = count(&db, "SELECT count(*) FROM webhook_deliveries").await;
    assert_eq!(deliveries, i64::try_from(events).unwrap());
    let jobs = count(
        &db,
        "SELECT count(*) FROM jobs WHERE kind = 'webhook.deliver'",
    )
    .await;
    assert_eq!(jobs, deliveries, "one job per delivery");
    let orphans = count(
        &db,
        "SELECT count(*) FROM webhook_deliveries d WHERE (
             SELECT count(*) FROM jobs j
             WHERE j.kind = 'webhook.deliver' AND j.payload->>'delivery' = d.id::text
         ) <> 1",
    )
    .await;
    assert_eq!(orphans, 0, "every delivery has exactly one job");
    drop_db(db, &name, &admin_url).await;
}

/// Inserts a `file.renamed` event of `tenant` as a tenant move imports it (`moved_in`).
async fn import_event(db: &Database, tenant: TenantId, node: u128) -> i64 {
    sqlx::query_scalar(
        r#"INSERT INTO events (tenant_id, drive_id, node_id, kind, payload, moved_in)
           VALUES ($1, $2, $3, 'file.renamed', '{"name": {"old": "a", "new": "b"}}', true)
           RETURNING seq"#,
    )
    .bind(tenant.as_uuid())
    .bind(Uuid::from_u128(1))
    .bind(Uuid::from_u128(node))
    .fetch_one(db.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn moved_in_events_are_not_dispatched_again_but_may_be_replayed() {
    let Some((db, name, admin_url)) = fresh_db().await else {
        return;
    };
    let uow = Arc::new(PgUnitOfWork::new(&db));
    assert!(dispatcher(&uow).dispatch_batch().await.unwrap());
    let tenant = seed_tenant(&db).await;
    let start = count(&db, "SELECT COALESCE(max(seq), 0) FROM events").await;
    seed_subscription(&db, tenant, start).await;
    // The source shard dispatched these before the move; the tenant then writes a new event,
    // so one dispatch window holds both and the dispatcher reads the tenant's events.
    let imported = import_event(&db, tenant, 10).await;
    import_event(&db, tenant, 11).await;
    let mut tx = uow.begin().await.unwrap();
    let new = NewEvent::new(tenant, EventKind::FileRenamed, None)
        .drive(DriveId::from_uuid(Uuid::from_u128(1)))
        .node_id(rustdrive_domain::NodeId::from_uuid(Uuid::from_u128(12)))
        .change("name", "a", "b");
    let local = tx.events().append(&new).await.unwrap();
    tx.commit().await.unwrap();
    dispatch_all(&dispatcher(&uow)).await;

    let delivered: Vec<i64> = sqlx::query_scalar("SELECT event_seq FROM webhook_deliveries")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(delivered, [local.0], "only the event written on this shard");

    let mut tx = uow.begin().await.unwrap();
    let subscription = tx.webhooks().active(tenant).await.unwrap().remove(0);
    let query = EventQuery {
        tenant,
        after: EventSeq(imported - 1),
        up_to: EventSeq(imported),
        drives: None,
        visible_to: None,
        quota: None,
        limit: 1,
    };
    let event = tx.event_reader().read(&query).await.unwrap().remove(0);
    let first = new_delivery(
        DeliveryId::from_uuid(Uuid::now_v7()),
        &subscription,
        &event,
        SystemClock.now(),
    );
    assert!(!tx.webhook_deliveries().insert_new(&first).await.unwrap());
    let replay = WebhookDelivery {
        id: DeliveryId::from_uuid(Uuid::now_v7()),
        generation: 1,
        ..first
    };
    assert!(
        tx.webhook_deliveries().insert_new(&replay).await.unwrap(),
        "an explicit replay"
    );
    tx.rollback().await.unwrap();
    drop_db(db, &name, &admin_url).await;
}
