//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! Each test runs in its own fresh database.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use rustdrive_application::{HealthProbe, UnitOfWork};
use rustdrive_domain::{EventKind, NewEvent, SubjectId, TenantId};
use rustdrive_postgres::{Database, DbSettings, MIGRATOR, PgUnitOfWork};
use sqlx::Connection;
use uuid::Uuid;

/// Inserts a bare tenant row (the tenant repository is not part of this crate yet).
async fn seed_tenant(db: &Database) -> TenantId {
    seed_tenant_n(db, 0xA).await
}

async fn seed_tenant_n(db: &Database, n: u128) -> TenantId {
    let id = Uuid::from_u128(n);
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(id)
    .bind(format!("{n:x}"))
    .execute(db.pool())
    .await
    .unwrap();
    TenantId::from_uuid(id)
}

async fn event_count(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn every_phase_1_table_is_tenant_scoped() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tables = [
        "tenant_keks",
        "key_rotations",
        "drives",
        "drive_members",
        "blobs",
        "nodes",
        "node_stars",
        "versions",
        "uploads",
        "events",
        "jobs",
        "idempotency_keys",
        "audit_log",
        "audit_checkpoints",
    ];
    for table in tables {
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
    }
}

/// The phase-2 tables (decision B12): each has a NOT NULL `tenant_id`, and every foreign key
/// and index it has leads with it (the outbox's delivery-order indexes excepted).
#[tokio::test]
async fn every_phase_2_table_is_tenant_scoped() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tables = [
        "groups",
        "group_members",
        "permissions",
        "share_index",
        "relationship_outbox",
        "rebac_backfill_progress",
        "share_links",
        "file_requests",
        "file_request_uploads",
    ];
    for table in tables {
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
        for fk in foreign_keys {
            assert!(fk.starts_with("FOREIGN KEY (tenant_id"), "{table}: {fk}");
        }
    }
    let unscoped: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE tablename = ANY($1) AND indexdef NOT LIKE '%(tenant_id%'",
    )
    .bind(&tables[..])
    .fetch_all(db.pool())
    .await
    .unwrap();
    let mut unscoped: Vec<&str> = unscoped.iter().map(String::as_str).collect();
    unscoped.sort_unstable();
    assert_eq!(
        unscoped,
        [
            // Deployment-wide by design: a token arrives without a tenant.
            "file_requests_token",
            "relationship_outbox_done",
            "relationship_outbox_pending",
            // Objects are `type:uuid`, unique across tenants (migration 0350).
            "relationship_outbox_pending_objects",
            "relationship_outbox_pkey",
            "share_links_token",
        ]
    );
}

#[tokio::test]
async fn nodes_are_not_quarantined_by_default() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let (default, nullable): (String, String) = sqlx::query_as(
        "SELECT column_default, is_nullable FROM information_schema.columns
         WHERE table_name = 'nodes' AND column_name = 'quarantined'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!((default.as_str(), nullable.as_str()), ("false", "NO"));
}

/// A delivery lease is a token with an expiry, and only a pending entry holds one (D-2.4).
#[tokio::test]
async fn outbox_leases_are_whole_and_only_on_pending_entries() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let insert = |state: &'static str, token: Option<Uuid>, until: bool| {
        sqlx::query(
            "INSERT INTO relationship_outbox
                 (tenant_id, payload, state, objects, lease_token, lease_until, delivered_at)
             VALUES ($1, '{}', $2, ARRAY['file:1'], $3,
                     CASE WHEN $4 THEN now() END,
                     CASE WHEN $2 = 'delivered' THEN now() END)",
        )
        .bind(tenant.as_uuid())
        .bind(state)
        .bind(token)
        .bind(until)
        .execute(db.pool())
    };
    insert("pending", None, false).await.unwrap();
    insert("pending", Some(Uuid::now_v7()), true).await.unwrap();
    for (state, token, until) in [
        ("pending", Some(Uuid::now_v7()), false),
        ("pending", None, true),
        ("delivered", Some(Uuid::now_v7()), true),
    ] {
        let err = insert(state, token, until).await.unwrap_err();
        assert!(err.to_string().contains("check constraint"), "{err}");
    }
}

/// The role rules of the D-2.2 model hold in the schema too: groups hold viewer or editor, the
/// organization viewer only.
#[tokio::test]
async fn grants_to_groups_and_the_org_are_limited_by_role() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let root = seed_drive_root(&db, tenant).await;
    let grant = |kind: &'static str, subject: &'static str, role: &'static str| {
        sqlx::query(
            "INSERT INTO permissions (tenant_id, id, node_id, subject_kind, subject_id, role,
                                      granted_by)
             VALUES ($1, $2, $3, $4, $5, $6, 'alice')",
        )
        .bind(tenant.as_uuid())
        .bind(Uuid::now_v7())
        .bind(root)
        .bind(kind)
        .bind(subject)
        .bind(role)
        .execute(db.pool())
    };
    grant("user", "bob", "owner").await.unwrap();
    grant("group", "g1", "editor").await.unwrap();
    grant("org", "org-a", "viewer").await.unwrap();
    for (kind, subject, role) in [
        ("group", "g2", "owner"),
        ("group", "g3", "commenter"),
        ("org", "org-b", "editor"),
    ] {
        let err = grant(kind, subject, role).await.unwrap_err();
        assert!(err.to_string().contains("check constraint"), "{err}");
    }
    let again = grant("user", "bob", "viewer").await.unwrap_err();
    assert!(
        again.to_string().contains("permissions_one_per_subject"),
        "{again}"
    );
}

/// A personal drive and its root folder, inserted raw; returns the root's id.
async fn seed_drive_root(db: &Database, tenant: TenantId) -> Uuid {
    let (drive, root) = (Uuid::now_v7(), Uuid::now_v7());
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by)
         VALUES ($1, $2, 'personal', 'alice', 'My Drive', $3, 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, kind, name, path, depth, created_by)
         VALUES ($1, $3, $2, 'folder', 'My Drive', text2ltree(replace($3::text, '-', '')), 0,
                 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(drive)
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    root
}

#[tokio::test]
async fn job_dedup_keys_are_scoped_to_the_tenant() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let insert = |tenant: TenantId, id: u128| {
        sqlx::query(
            "INSERT INTO jobs (tenant_id, id, kind, max_attempts, dedup_key)
             VALUES ($1, $2, 'keys.rotate', 3, 'rotate')",
        )
        .bind(tenant.as_uuid())
        .bind(Uuid::from_u128(id))
        .execute(db.pool())
    };
    let a = seed_tenant_n(&db, 0xA).await;
    let b = seed_tenant_n(&db, 0xB).await;

    insert(a, 1).await.unwrap();
    insert(b, 2)
        .await
        .expect("another tenant may use the same key");
    let dup = insert(a, 3).await.unwrap_err();
    assert!(dup.to_string().contains("jobs_dedup"), "{dup}");
}

#[tokio::test]
async fn events_record_the_writing_transaction() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let uow = PgUnitOfWork::new(&db);

    let mut tx = uow.begin().await.unwrap();
    let event = NewEvent::new(
        tenant,
        EventKind::DriveCreated,
        Some(SubjectId::new("alice")),
    )
    .field("name", "Team")
    .audited();
    let seq = tx.events().append(&event).await.unwrap();
    tx.commit().await.unwrap();

    let (kind, audited, xid_type): (String, bool, String) =
        sqlx::query_as("SELECT kind, audited, pg_typeof(xid)::text FROM events WHERE seq = $1")
            .bind(seq.0)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        (kind.as_str(), audited, xid_type.as_str()),
        ("drive.created", true, "xid8")
    );
}

#[tokio::test]
async fn dropping_a_transaction_rolls_it_back() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let uow = PgUnitOfWork::new(&db);

    let mut tx = uow.begin().await.unwrap();
    tx.events()
        .append(&NewEvent::new(tenant, EventKind::DriveCreated, None))
        .await
        .unwrap();
    drop(tx);
    assert_eq!(event_count(&db).await, 0);

    let mut tx = uow.begin().await.unwrap();
    tx.events()
        .append(&NewEvent::new(tenant, EventKind::DriveCreated, None))
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(event_count(&db).await, 0);
}

#[tokio::test]
async fn an_unknown_node_reads_as_none() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let mut tx = PgUnitOfWork::new(&db).begin().await.unwrap();
    let node = tx
        .tree()
        .get(
            TenantId::from_uuid(Uuid::nil()),
            rustdrive_domain::NodeId::from_uuid(Uuid::nil()),
        )
        .await
        .unwrap();
    assert_eq!(node, None);
}

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl std::ops::Deref for TestDb {
    type Target = Database;
    fn deref(&self) -> &Database {
        &self.db
    }
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        // Drop runs inside the test's runtime, so the cleanup gets a runtime of its own.
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

async fn fresh_db() -> Option<TestDb> {
    // The clock alone collides when tests start in the same microsecond (macOS clock
    // resolution); the process id and a counter make the name unique.
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is `rd_test_` plus digits and underscores, so interpolating it is safe.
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
    let db = TestDb {
        db,
        admin_url,
        name,
    };
    Some(db)
}

#[tokio::test]
async fn empty_database_has_every_migration_pending() {
    let Some(db) = fresh_db().await else { return };
    let status = db.status().await.unwrap();
    assert!(status.applied.is_empty());
    assert_eq!(status.pending.len(), MIGRATOR.iter().count());
    assert!(!status.is_current());
}

#[tokio::test]
async fn migrate_is_idempotent() {
    let Some(db) = fresh_db().await else { return };
    let first = db.migrate().await.unwrap();
    assert!(
        !first.is_empty(),
        "first run applies the bundled migrations"
    );
    assert!(db.status().await.unwrap().is_current());
    let second = db.migrate().await.unwrap();
    assert!(second.is_empty(), "second run applies nothing");
}

#[tokio::test]
async fn probe_requires_a_current_schema() {
    let Some(db) = fresh_db().await else { return };
    let err = db.check().await.unwrap_err().to_string();
    assert!(err.contains("rustdrive migrate"), "{err}");
    db.migrate().await.unwrap();
    db.check().await.unwrap();
}

#[tokio::test]
async fn probe_fails_without_leaking_the_url() {
    let db = Database::connect_lazy(&DbSettings {
        url: "postgres://user:hunter2@127.0.0.1:1/none".into(),
        max_connections: 1,
    })
    .unwrap();
    let err = db.check().await.unwrap_err().to_string();
    assert!(
        !err.contains("hunter2"),
        "probe error leaked the password: {err}"
    );
}

/// The phase-3 tables (decision C1): each has a NOT NULL `tenant_id`, every foreign key leads
/// with it, the node-scoped ones cascade from `nodes`, and every index leads with it except the
/// GIN index on metadata documents.
#[tokio::test]
async fn every_phase_3_table_is_tenant_scoped() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tables = [
        "metadata_schemas",
        "metadata",
        "labels",
        "node_labels",
        "annotations",
        "comments",
        "comment_mentions",
    ];
    for table in tables {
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
        let node_scoped = !matches!(table, "metadata_schemas" | "labels");
        let cascades = foreign_keys
            .iter()
            .any(|fk| fk.contains("REFERENCES nodes(tenant_id, id) ON DELETE CASCADE"));
        assert_eq!(cascades, node_scoped, "{table}: {foreign_keys:?}");
    }
    let unscoped: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE tablename = ANY($1) AND indexdef NOT LIKE '%(tenant_id%'",
    )
    .bind(&tables[..])
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(unscoped, ["metadata_doc"]);
}

/// A folder below `root`, inserted raw.
async fn seed_child(db: &Database, tenant: TenantId, root: Uuid) -> Uuid {
    let child = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            created_by)
         SELECT tenant_id, $3, drive_id, id, 'folder', 'child',
                path || text2ltree(replace($3::text, '-', '')), 1, 'alice'
         FROM nodes WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant.as_uuid())
    .bind(root)
    .bind(child)
    .execute(db.pool())
    .await
    .unwrap();
    child
}

async fn count_rows(db: &Database, table: &str) -> i64 {
    // `table` is one of this file's literals.
    let sql = format!("SELECT count(*) FROM {table}");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// Purge needs no new code: deleting a node removes its documents, labels, annotations,
/// comments and mentions; the catalog's label stays.
#[tokio::test]
async fn phase_3_rows_go_with_their_node() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let root = seed_drive_root(&db, tenant).await;
    let node = seed_child(&db, tenant, root).await;
    let (label, root_comment, reply) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
    let t = tenant.as_uuid();
    let statements = [
        "INSERT INTO metadata (tenant_id, node_id, namespace, doc, updated_by)
         VALUES ($1, $2, 'legal.contract', '{\"status\": \"signed\"}', 'alice')",
        "INSERT INTO labels (tenant_id, id, name, color, created_by)
         VALUES ($1, $3, 'Finance', '#2e7d32', 'alice')",
        "INSERT INTO node_labels (tenant_id, node_id, label_id, added_by)
         VALUES ($1, $2, $3, 'alice')",
        "INSERT INTO annotations (tenant_id, id, node_id, version_id, anchor, body, author)
         VALUES ($1, $4, $2, $5, '{\"type\": \"text_range\", \"start\": 0, \"end\": 4}',
                 '{\"text\": \"typo\"}', 'alice')",
        "INSERT INTO comments (tenant_id, id, node_id, thread_id, author, body)
         VALUES ($1, $4, $2, $4, 'alice', 'hello @bob')",
        "INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
         VALUES ($1, $5, $2, $4, $4, 'bob', 'hi')",
        "INSERT INTO comment_mentions (tenant_id, comment_id, node_id, subject_id)
         VALUES ($1, $4, $2, 'bob')",
    ];
    for sql in statements {
        sqlx::query(sql)
            .bind(t)
            .bind(node)
            .bind(label)
            .bind(root_comment)
            .bind(reply)
            .execute(db.pool())
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    sqlx::query("DELETE FROM nodes WHERE tenant_id = $1 AND id = $2")
        .bind(t)
        .bind(node)
        .execute(db.pool())
        .await
        .unwrap();
    for table in [
        "metadata",
        "node_labels",
        "annotations",
        "comments",
        "comment_mentions",
    ] {
        assert_eq!(count_rows(&db, table).await, 0, "{table}");
    }
    assert_eq!(count_rows(&db, "labels").await, 1);
}

/// The constraints the adapters rely on: `system.labels` is never stored, documents are
/// objects, a comment's thread exists, colors are `#rrggbb`, and label names are unique
/// case-insensitively.
#[tokio::test]
async fn phase_3_constraints_reject_invalid_rows() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let node = seed_drive_root(&db, tenant).await;
    let t = tenant.as_uuid();
    let run = |sql: &'static str| {
        sqlx::query(sql)
            .bind(t)
            .bind(node)
            .bind(Uuid::now_v7())
            .execute(db.pool())
    };
    let invalid = [
        "INSERT INTO metadata (tenant_id, node_id, namespace, doc, updated_by)
         VALUES ($1, $2, 'system.labels', '{}', 'alice')",
        "INSERT INTO metadata (tenant_id, node_id, namespace, doc, updated_by)
         VALUES ($1, $2, 'legal.contract', '[]', 'alice')",
        "INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
         VALUES ($1, $3, $2, gen_random_uuid(), gen_random_uuid(), 'alice', 'x')",
        "INSERT INTO labels (tenant_id, id, name, color, created_by)
         VALUES ($1, $3, 'x', 'red', 'alice')",
    ];
    for sql in invalid {
        let err = run(sql).await.unwrap_err().to_string();
        assert!(err.contains("constraint"), "{sql}: {err}");
    }
    run("INSERT INTO labels (tenant_id, id, name, color, created_by)
         VALUES ($1, $3, 'Finance', '#000000', 'alice')")
    .await
    .unwrap();
    let twin = run("INSERT INTO labels (tenant_id, id, name, color, created_by)
                    VALUES ($1, $3, 'FINANCE', '#000000', 'alice')");
    let err = twin.await.unwrap_err().to_string();
    assert!(err.contains("labels_name"), "{err}");
}

/// Metadata equality compiles to `doc @> $1` (D-3.2), which the GIN index answers.
#[tokio::test]
async fn metadata_containment_uses_the_gin_index() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let root = seed_drive_root(&db, tenant).await;
    sqlx::query(
        "INSERT INTO metadata (tenant_id, node_id, namespace, doc, updated_by)
         VALUES ($1, $2, 'legal.contract', '{\"status\": \"signed\"}', 'alice')",
    )
    .bind(tenant.as_uuid())
    .bind(root)
    .execute(db.pool())
    .await
    .unwrap();
    let mut conn = db.pool().acquire().await.unwrap();
    // A one-row table is read sequentially otherwise; the question is whether the index can
    // answer `@>` at all.
    sqlx::query("SET enable_seqscan = off")
        .execute(&mut *conn)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT node_id FROM metadata WHERE doc @> '{\"status\": \"signed\"}'::jsonb",
    )
    .fetch_all(&mut *conn)
    .await
    .unwrap();
    sqlx::query("RESET enable_seqscan")
        .execute(&mut *conn)
        .await
        .unwrap();
    let plan = plan.join("\n");
    assert!(plan.contains("metadata_doc"), "{plan}");
}

/// Comment threads stay whole (migration 0504): a root that has a reply cannot be deleted,
/// even by a transaction that counted no replies before the reply committed, so the reply is
/// never lost; a reply and a mention stay on their comment's file, and a reply names the root
/// as its parent. Deleting the file still removes the whole thread.
#[tokio::test]
async fn comment_threads_keep_their_replies_and_their_file() {
    let Some(db) = fresh_db().await else { return };
    db.migrate().await.unwrap();
    let tenant = seed_tenant(&db).await;
    let root = seed_drive_root(&db, tenant).await;
    let file = seed_child(&db, tenant, root).await;
    let other = seed_child(&db, tenant, file).await;
    let (thread, reply) = (Uuid::now_v7(), Uuid::now_v7());
    let run = |sql: &'static str, node: Uuid, id: Uuid| {
        sqlx::query(sql)
            .bind(tenant.as_uuid())
            .bind(node)
            .bind(thread)
            .bind(id)
            .execute(db.pool())
    };
    run(
        "INSERT INTO comments (tenant_id, id, node_id, thread_id, author, body)
         VALUES ($1, $4, $2, $3, 'alice', 'root')",
        file,
        thread,
    )
    .await
    .unwrap();
    let invalid = [
        // A reply on another file than its thread.
        (
            "INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
             VALUES ($1, $4, $2, $3, $3, 'bob', 'x')",
            other,
        ),
        // A reply whose parent is not its thread's root.
        (
            "INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
             VALUES ($1, $4, $2, $3, $4, 'bob', 'x')",
            file,
        ),
        // A mention on another file than its comment.
        (
            "INSERT INTO comment_mentions (tenant_id, comment_id, node_id, subject_id)
             VALUES ($1, $3, $2, $4::text)",
            other,
        ),
    ];
    for (sql, node) in invalid {
        let err = run(sql, node, Uuid::now_v7())
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("constraint"), "{sql}: {err}");
    }
    run(
        "INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
         VALUES ($1, $4, $2, $3, $3, 'bob', 'reply')",
        file,
        reply,
    )
    .await
    .unwrap();

    // What a deleting transaction that read a reply count of 0 runs after the reply committed.
    let delete_root = sqlx::query("DELETE FROM comments WHERE tenant_id = $1 AND id = $2")
        .bind(tenant.as_uuid())
        .bind(thread)
        .execute(db.pool());
    let err = delete_root.await.unwrap_err().to_string();
    assert!(err.contains("constraint"), "{err}");
    assert_eq!(count_rows(&db, "comments").await, 2);

    // `other` sits below `file`; one statement removes both.
    sqlx::query("DELETE FROM nodes WHERE tenant_id = $1 AND id IN ($2, $3)")
        .bind(tenant.as_uuid())
        .bind(file)
        .bind(other)
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(count_rows(&db, "comments").await, 0);
}
