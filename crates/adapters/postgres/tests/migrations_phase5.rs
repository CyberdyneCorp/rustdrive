//! The phase-5 schema (migrations 0800 to 0802, decision C1). Needs
//! `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise. Each
//! test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_domain::{EventSeq, WebhookId, webhook_id};
use rustdrive_postgres::{Database, DbSettings};
use sqlx::Connection;
use uuid::Uuid;

/// Every phase-5 table but the dispatcher's one-row state.
const TABLES: [&str; 7] = [
    "webhook_subscriptions",
    "webhook_deliveries",
    "webhook_attempts",
    "hook_components",
    "hook_bindings",
    "hook_runs",
    "tenant_egress",
];

/// A fresh database, dropped by [`TestDb::drop`].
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
            "rd_test_p5_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_p5_` plus digits and underscores, so interpolating it is safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let db = Database::connect_lazy(&DbSettings {
            url: format!("{base}/{name}"),
            max_connections: 2,
        })
        .unwrap();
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

async fn seed_tenant(db: &Database) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(id.simple().to_string())
    .execute(db.pool())
    .await
    .unwrap();
    id
}

/// A shared drive and its root folder, inserted raw. Returns the root's ID.
async fn seed_root(db: &Database, tenant: Uuid) -> Uuid {
    let (drive, root) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, name, root_id, created_by)
         VALUES ($1, $2, 'shared', 'Finance', $3, 'alice')",
    )
    .bind(tenant)
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, kind, name, path, depth, created_by)
         VALUES ($1, $3, $2, 'folder', 'root', text2ltree(replace($3::text, '-', '')), 0,
                 'alice')",
    )
    .bind(tenant)
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    root
}

async fn count_rows(db: &Database, table: &str) -> i64 {
    // `table` is one of this file's literals.
    let sql = format!("SELECT count(*) FROM {table}");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// Inserts a subscription, a delivery and an attempt, a component, a binding on `folder` and a
/// run of it, and an allowlist, binding `$1` tenant, `$2` folder, `$3` subscription, `$4`
/// delivery, `$5` component, `$6` binding and `$7` the delivery's `webhook-id`.
const SEED: [&str; 7] = [
    "INSERT INTO webhook_subscriptions (tenant_id, id, owner_id, target_url, secret_sealed,
                                        kek_version, start_seq)
     VALUES ($1, $3, 'alice', 'https://hooks.example.com/rd', '\\x00', 1, 0)",
    "INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq, event_kind,
                                     generation, webhook_id)
     VALUES ($1, $4, $3, 7, 'file.created', 0, $7)",
    "INSERT INTO webhook_attempts (tenant_id, delivery_id, attempt, status, response_code,
                                   error_class)
     VALUES ($1, $4, 1, 'failed', 503, 'http_status')",
    "INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size, wasm,
                                  created_by)
     VALUES ($1, $5, 'reject_executables', 1, repeat('a', 64), '0.1.0', 1, '\\x00', 'root')",
    "INSERT INTO hook_bindings (tenant_id, id, component_id, trigger, folder_id, enabled)
     VALUES ($1, $6, $5, 'pre_commit', $2, true)",
    "INSERT INTO hook_runs (tenant_id, id, binding_id, component_id, trigger, outcome, reason)
     VALUES ($1, gen_random_uuid(), $6, $5, 'pre_commit', 'rejected', 'no executables')",
    "INSERT INTO tenant_egress (tenant_id, allowlist, updated_by)
     VALUES ($1, ARRAY['*.example.com'], 'root')",
];

struct Ids {
    tenant: Uuid,
    folder: Uuid,
    subscription: Uuid,
    delivery: Uuid,
    component: Uuid,
    binding: Uuid,
}

async fn seed(db: &Database) -> Ids {
    let tenant = seed_tenant(db).await;
    let ids = Ids {
        tenant,
        folder: seed_root(db, tenant).await,
        subscription: Uuid::now_v7(),
        delivery: Uuid::now_v7(),
        component: Uuid::now_v7(),
        binding: Uuid::now_v7(),
    };
    let msg = webhook_id(WebhookId::from_uuid(ids.subscription), EventSeq(7));
    for sql in SEED {
        sqlx::query(sql)
            .bind(ids.tenant)
            .bind(ids.folder)
            .bind(ids.subscription)
            .bind(ids.delivery)
            .bind(ids.component)
            .bind(ids.binding)
            .bind(&msg)
            .execute(db.pool())
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    ids
}

#[tokio::test]
async fn phase_5_migrations_apply_twice_cleanly() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let first = test.db.migrate().await.unwrap();
    for version in [800, 801, 802] {
        assert!(first.contains(&version), "{version} applied: {first:?}");
    }
    assert_eq!(test.db.migrate().await.unwrap().len(), 0);
    let after: Option<i64> =
        sqlx::query_scalar("SELECT after_seq FROM webhook_dispatch_state WHERE singleton")
            .fetch_one(test.db.pool())
            .await
            .unwrap();
    assert_eq!(after, None, "the dispatcher has not run yet");
    test.drop().await;
}

/// Each table has a NOT NULL `tenant_id` that leads every foreign key and index, except the
/// indexes of the cross-tenant retention sweeps.
#[tokio::test]
async fn every_phase_5_table_is_tenant_scoped() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let db = &test.db;
    db.migrate().await.unwrap();
    for table in TABLES {
        let has_tenant: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns
                            WHERE table_name = $1 AND column_name = 'tenant_id'
                              AND is_nullable = 'NO')",
        )
        .bind(table)
        .fetch_one(db.pool())
        .await
        .unwrap();
        assert!(has_tenant, "{table} lacks a NOT NULL tenant_id");
        let foreign_keys: Vec<String> = sqlx::query_scalar(
            "SELECT pg_get_constraintdef(oid) FROM pg_constraint
             WHERE conrelid = $1::regclass AND contype = 'f'",
        )
        .bind(table)
        .fetch_all(db.pool())
        .await
        .unwrap();
        assert!(!foreign_keys.is_empty(), "{table} has no foreign key");
        for fk in &foreign_keys {
            assert!(fk.starts_with("FOREIGN KEY (tenant_id"), "{table}: {fk}");
        }
    }
    let unscoped: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE tablename = ANY($1) AND indexdef NOT LIKE '%(tenant_id%' ORDER BY indexname",
    )
    .bind(&TABLES[..])
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        unscoped,
        [
            "hook_runs_retention",
            "webhook_attempts_retention",
            "webhook_deliveries_retention",
        ]
    );
    test.drop().await;
}

/// Deleting the filter folder deletes its binding (the run keeps its record without it);
/// deleting a subscription deletes its deliveries and attempts.
#[tokio::test]
async fn phase_5_rows_go_with_their_parents() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let db = &test.db;
    db.migrate().await.unwrap();
    let ids = seed(db).await;
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query("DELETE FROM nodes WHERE tenant_id = $1 AND id = $2")
        .bind(ids.tenant)
        .bind(ids.folder)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM drives WHERE tenant_id = $1 AND root_id = $2")
        .bind(ids.tenant)
        .bind(ids.folder)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count_rows(db, "hook_bindings").await, 0);
    let orphaned: i64 =
        sqlx::query_scalar("SELECT count(*) FROM hook_runs WHERE binding_id IS NULL")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(orphaned, 1, "the run outlives its binding");
    sqlx::query("DELETE FROM webhook_subscriptions WHERE tenant_id = $1 AND id = $2")
        .bind(ids.tenant)
        .bind(ids.subscription)
        .execute(db.pool())
        .await
        .unwrap();
    for table in ["webhook_deliveries", "webhook_attempts"] {
        assert_eq!(count_rows(db, table).await, 0, "{table}");
    }
    test.drop().await;
}

/// The constraints the adapters rely on: one delivery per (subscription, event, generation),
/// one version number per component name, a disabled subscription names its reason, hook
/// names are `HookName`s, a test run has no binding, size bounds are ordered.
#[tokio::test]
async fn phase_5_constraints_reject_invalid_rows() {
    let Some(test) = TestDb::new().await else {
        return;
    };
    let db = &test.db;
    db.migrate().await.unwrap();
    let ids = seed(db).await;
    let msg = webhook_id(WebhookId::from_uuid(ids.subscription), EventSeq(7));
    let invalid = [
        // The dispatcher's idempotency key.
        "INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq, event_kind,
                                         generation, webhook_id)
         VALUES ($1, gen_random_uuid(), $2, 7, 'file.created', 0, $5)",
        "INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq, event_kind,
                                         generation, webhook_id)
         VALUES ($1, gen_random_uuid(), $2, 8, 'file.created', 0, 'msg_x')",
        "UPDATE webhook_subscriptions SET status = 'disabled' WHERE tenant_id = $1",
        "INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size,
                                      wasm, created_by)
         VALUES ($1, gen_random_uuid(), 'reject_executables', 1, repeat('b', 64), '0.1.0', 1,
                 '\\x00', 'root')",
        "INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size,
                                      wasm, created_by)
         VALUES ($1, gen_random_uuid(), 'exif-extractor', 1, repeat('b', 64), '0.1.0', 1,
                 '\\x00', 'root')",
        "INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size,
                                      wasm, created_by)
         VALUES ($1, gen_random_uuid(), 'pdf_text', 1, repeat('b', 64), '0.1.0', 2, '\\x00',
                 'root')",
        "INSERT INTO hook_runs (tenant_id, id, binding_id, component_id, trigger, outcome)
         VALUES ($1, gen_random_uuid(), $4, $3, 'test', 'accepted')",
        "INSERT INTO hook_bindings (tenant_id, id, component_id, trigger, min_size, max_size)
         VALUES ($1, gen_random_uuid(), $3, 'post_commit', 10, 9)",
        "INSERT INTO hook_bindings (tenant_id, id, component_id, trigger)
         VALUES ($1, gen_random_uuid(), $3, 'test')",
    ];
    for sql in invalid {
        let err = sqlx::query(sql)
            .bind(ids.tenant)
            .bind(ids.subscription)
            .bind(ids.component)
            .bind(ids.binding)
            .bind(&msg)
            .execute(db.pool())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("constraint"), "{sql}: {err}");
    }
    let replay = "INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq,
                                                  event_kind, generation, webhook_id)
                  VALUES ($1, gen_random_uuid(), $2, 7, 'file.created', 1, $3)
                  ON CONFLICT DO NOTHING";
    let inserted = sqlx::query(replay)
        .bind(ids.tenant)
        .bind(ids.subscription)
        .bind(&msg)
        .execute(db.pool())
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(
        inserted, 1,
        "a replay is a new generation with the same webhook-id"
    );
    test.drop().await;
}
