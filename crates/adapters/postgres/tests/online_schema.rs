//! The online move's schema (phase 9, W1-CORE, tasks 1.3 and 1.4; decisions L4, L7, L8, L9,
//! L12 and L16): shard migrations 1200–1205 apply on a phase-8 shard holding a tenant and a
//! second run applies nothing; the replica-only triggers never fire in a normal session and do
//! in a replication session; the applied-key log stays empty unless the move is tracking; the
//! replication grants cover exactly the published tables and nothing when the role is missing;
//! catalog migration 1240 accepts every online step and refuses unknown or foreign ones.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: replication sessions set
//! `session_replication_role`, and the grant test creates a role); skipped otherwise. Each test
//! runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{MoveMode, MoveStep};
use rustdrive_postgres::catalog::CatalogDb;
use rustdrive_postgres::{DbSettings, MIGRATOR};
use sqlx::migrate::Migrator;
use sqlx::{Connection, Executor, PgConnection};
use uuid::Uuid;

use moves_support::{TestDb, empty_db, execute, seed, shard_db, tenant};

/// The first shard migration of phase 9.
const PHASE_9: i64 = 1200;

/// Every table a move publishes: the copied tables of the manifest and the marker table.
const PUBLISHED: usize = 56 + 1;

async fn scalar<T>(conn: &mut PgConnection, sql: &str) -> T
where
    (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    T: Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(conn)
        .await
        .unwrap()
}

/// A connection to `db` detached from its pool, as a replication worker runs when `replica`.
async fn session(db: &TestDb, replica: bool) -> PgConnection {
    let mut conn = PgConnection::connect(&db.url).await.unwrap();
    if replica {
        conn.execute("SET session_replication_role = replica")
            .await
            .unwrap();
    }
    conn
}

/// Records `tenant` as the destination of a move, `tracking` or not.
async fn record_destination(db: &TestDb, tenant: TenantId, tracking: bool) -> Uuid {
    let move_id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO move_replication (move_id, tenant_id, role, subscription_oid, tracking)
         VALUES ($1, $2, 'destination', 16384, $3)",
    )
    .bind(move_id)
    .bind(tenant.as_uuid())
    .bind(tracking)
    .execute(db.pool())
    .await
    .unwrap();
    move_id
}

/// Inserts one event of `tenant` on `conn` and returns its `moved_in`.
async fn insert_event(conn: &mut PgConnection, tenant: TenantId) -> bool {
    sqlx::query_scalar(
        "INSERT INTO events (tenant_id, actor_id, kind, payload)
         VALUES ($1, 'eve', 'authz.denied', '{}') RETURNING moved_in",
    )
    .bind(tenant.as_uuid())
    .fetch_one(conn)
    .await
    .unwrap()
}

async fn applied_keys(db: &TestDb) -> Vec<(String, String, String)> {
    sqlx::query_as("SELECT table_name, pk::text, op FROM move_applied_keys ORDER BY 1, 2")
        .fetch_all(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn phase_9_migrations_apply_on_a_phase_8_shard_once() {
    let Some(db) = empty_db().await else { return };
    let phase_8 = MIGRATOR
        .iter()
        .filter(|m| m.version < PHASE_9)
        .cloned()
        .collect();
    Migrator::with_migrations(phase_8)
        .run(db.pool())
        .await
        .unwrap();
    let t = tenant(0x91);
    seed(&db, t, 3).await;

    let applied = db.migrate().await.unwrap();
    let phase_9: Vec<i64> = MIGRATOR
        .iter()
        .map(|m| m.version)
        .filter(|v| *v >= PHASE_9)
        .collect();
    assert_eq!(applied, phase_9);
    assert!(
        applied.iter().all(|v| (1200..=1209).contains(v)),
        "{applied:?}"
    );
    assert_eq!(db.migrate().await.unwrap(), Vec::<i64>::new(), "second run");

    let mut conn = session(&db, false).await;
    let paused: Option<String> = sqlx::query_scalar(
        "SELECT claims_paused_at::text FROM tenant_residency WHERE tenant_id = $1",
    )
    .bind(t.as_uuid())
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(paused, None, "the tenant's claims are not paused");
    let moved_in: i64 = scalar(&mut conn, "SELECT count(*) FROM events WHERE moved_in").await;
    assert_eq!(moved_in, 0, "existing events keep moved_in = false");
    let tracked: i64 = scalar(
        &mut conn,
        "SELECT count(*) FROM pg_trigger
         WHERE tgname = 'rustdrive_move_track_applied' AND tgenabled = 'R'",
    )
    .await;
    assert_eq!(tracked, 56, "one replica-only trigger per copied table");
}

#[tokio::test]
async fn replica_triggers_never_fire_in_a_normal_session() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0x92);
    seed(&db, t, 1).await;
    record_destination(&db, t, true).await;

    let mut normal = session(&db, false).await;
    assert!(!insert_event(&mut normal, t).await, "not moved_in");
    execute(&db, "UPDATE labels SET color = '#000001'").await;
    assert_eq!(applied_keys(&db).await, Vec::new(), "nothing logged");

    let mut replica = session(&db, true).await;
    assert!(
        insert_event(&mut replica, t).await,
        "a replicated event is moved_in"
    );
    let updated: bool = sqlx::query_scalar(
        "UPDATE events SET payload = '{\"again\": true}'
         WHERE tenant_id = $1 AND seq = (SELECT min(seq) FROM events WHERE tenant_id = $1)
         RETURNING moved_in",
    )
    .bind(t.as_uuid())
    .fetch_one(&mut replica)
    .await
    .unwrap();
    assert!(updated, "a replicated update marks the event too");
    let logged = applied_keys(&db).await;
    assert_eq!(logged.len(), 2, "{logged:?}");
    assert!(logged.iter().all(|(table, _, _)| table == "events"));
}

#[tokio::test]
async fn applied_keys_are_logged_only_while_the_move_tracks() {
    let Some(db) = shard_db().await else { return };
    let t = tenant(0x93);
    seed(&db, t, 1).await;
    let move_id = record_destination(&db, t, false).await;
    let mut replica = session(&db, true).await;

    let label = "INSERT INTO labels (tenant_id, id, name, color, created_by)
                 VALUES ('{t}', '{id}', 'replicated', '#000000', 'apply')";
    let label_id = Uuid::now_v7();
    let label = label
        .replace("{t}", &t.as_uuid().to_string())
        .replace("{id}", &label_id.to_string());
    replica
        .execute(sqlx::AssertSqlSafe(label.clone()))
        .await
        .unwrap();
    assert_eq!(
        applied_keys(&db).await,
        Vec::new(),
        "the initial copy is not logged"
    );

    sqlx::query("UPDATE move_replication SET tracking = true WHERE move_id = $1")
        .bind(move_id)
        .execute(db.pool())
        .await
        .unwrap();
    for sql in [
        "UPDATE labels SET name = 'renamed' WHERE id = '{id}'",
        "UPDATE labels SET name = 'again' WHERE id = '{id}'",
    ] {
        let sql = sql.replace("{id}", &label_id.to_string());
        replica.execute(sqlx::AssertSqlSafe(sql)).await.unwrap();
    }
    let key = format!(
        "{{\"id\": \"{label_id}\", \"tenant_id\": \"{}\"}}",
        t.as_uuid()
    );
    let update = ("labels".to_owned(), key.clone(), "update".to_owned());
    assert_eq!(applied_keys(&db).await, [update], "one entry per row");

    let delete = format!("DELETE FROM labels WHERE id = '{label_id}'");
    replica.execute(sqlx::AssertSqlSafe(delete)).await.unwrap();
    let deleted = ("labels".to_owned(), key, "delete".to_owned());
    assert_eq!(applied_keys(&db).await, [deleted], "the last operation");

    // Another tenant's applied rows are not this move's.
    let other = tenant(0x94);
    seed(&db, other, 0).await;
    let other_label = label
        .replace(&t.as_uuid().to_string(), &other.as_uuid().to_string())
        .replace(&label_id.to_string(), &Uuid::now_v7().to_string());
    replica
        .execute(sqlx::AssertSqlSafe(other_label))
        .await
        .unwrap();
    assert_eq!(applied_keys(&db).await.len(), 1);
}

#[tokio::test]
async fn replication_grants_cover_the_published_tables_only() {
    let Some(db) = shard_db().await else { return };
    let mut conn = session(&db, false).await;
    let missing = format!("rd_missing_{}", std::process::id());
    let granted: i32 = scalar(
        &mut conn,
        &format!("SELECT rustdrive_grant_replication('{missing}')"),
    )
    .await;
    assert_eq!(granted, 0, "no role, no grant");

    let role = format!(
        "rd_repl_test_{}_{}",
        std::process::id(),
        Uuid::now_v7().simple()
    );
    conn.execute(sqlx::AssertSqlSafe(format!("CREATE ROLE {role} NOLOGIN")))
        .await
        .unwrap();
    let granted: i32 = scalar(
        &mut conn,
        &format!("SELECT rustdrive_grant_replication('{role}')"),
    )
    .await;
    let privilege = |table: &str, what: &str| {
        format!("SELECT has_table_privilege('{role}', '{table}', '{what}')")
    };
    let mut checks = Vec::new();
    for (table, what) in [
        ("tenants", "SELECT"),
        ("nodes", "SELECT"),
        ("events", "SELECT"),
        ("audit_log", "SELECT"),
        ("move_markers", "SELECT"),
        ("nodes", "INSERT"),
        ("audit_pending", "SELECT"),
        ("relationship_outbox", "SELECT"),
        ("tenant_residency", "SELECT"),
        ("move_replication", "SELECT"),
        ("move_applied_keys", "SELECT"),
        ("schema_meta", "SELECT"),
    ] {
        checks.push(scalar::<bool>(&mut conn, &privilege(table, what)).await);
    }
    let cleanup = format!("DROP OWNED BY {role}; DROP ROLE {role}");
    conn.execute(sqlx::AssertSqlSafe(cleanup)).await.unwrap();

    assert_eq!(granted, i32::try_from(PUBLISHED).unwrap());
    assert_eq!(
        checks,
        [
            true, true, true, true, true, false, false, false, false, false, false, false
        ]
    );
}

/// A catalog in `db` with shards `s0`, `s1` and one placement; returns the tenant.
async fn catalog(db: &TestDb) -> (CatalogDb, Uuid) {
    let catalog = CatalogDb::connect_lazy(&DbSettings {
        url: db.url.clone(),
        max_connections: 2,
    })
    .unwrap();
    let applied = catalog.migrate().await.unwrap();
    assert!(applied.contains(&1240), "{applied:?}");
    assert!(catalog.migrate().await.unwrap().is_empty(), "second run");
    let tenant = Uuid::now_v7();
    let seed = format!(
        "INSERT INTO shards (id) VALUES ('s0'), ('s1');
         INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, state)
         VALUES ('{tenant}', 'acme', 'abc123', 's0', 'active');"
    );
    catalog
        .pool()
        .execute(sqlx::AssertSqlSafe(seed))
        .await
        .unwrap();
    (catalog, tenant)
}

/// Inserts a move of `mode` at `step` (and `abort` requested); the SQLSTATE it fails with.
async fn insert_move(
    catalog: &CatalogDb,
    tenant: Uuid,
    mode: MoveMode,
    step: &str,
    abort: bool,
) -> Option<String> {
    let finished = matches!(step, "done" | "aborted");
    let result = sqlx::query(
        "INSERT INTO tenant_moves (id, tenant_id, from_shard, to_shard, mode, step, started_by,
                                   finished_at, abort_requested_at)
         VALUES ($1, $2, 's0', 's1', $3, $4, 'test',
                 CASE WHEN $5 THEN now() END, CASE WHEN $6 THEN now() END)",
    )
    .bind(Uuid::now_v7())
    .bind(tenant)
    .bind(mode.as_str())
    .bind(step)
    .bind(finished)
    .bind(abort)
    .execute(catalog.pool())
    .await;
    // One unfinished move per tenant: leave none behind.
    sqlx::query("DELETE FROM tenant_moves")
        .execute(catalog.pool())
        .await
        .unwrap();
    let err = result.err()?;
    err.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map(std::borrow::Cow::into_owned)
}

const CHECK_VIOLATION: Option<&str> = Some("23514");

#[tokio::test]
async fn the_catalog_accepts_every_online_step_and_refuses_unknown_ones() {
    let Some(db) = empty_db().await else { return };
    let (catalog, tenant) = catalog(&db).await;
    for mode in MoveMode::ALL {
        for step in MoveStep::ALL {
            let refused = insert_move(&catalog, tenant, *mode, step.as_str(), false).await;
            let expected = (!step.belongs_to(*mode)).then(|| "23514".to_owned());
            assert_eq!(refused, expected, "{mode} {step}");
        }
    }
    let online = MoveMode::Online;
    for unknown in ["moving", "SYNCING", ""] {
        let refused = insert_move(&catalog, tenant, online, unknown, false).await;
        assert_eq!(refused.as_deref(), CHECK_VIOLATION, "{unknown:?}");
    }
    for step in [
        "syncing",
        "catching_up",
        "quiescing",
        "final_sync",
        "verifying",
    ] {
        let refused = insert_move(&catalog, tenant, online, step, true).await;
        assert_eq!(refused, None, "an abort is accepted in {step}");
    }
    for step in ["cutting_over", "post_verifying", "cleanup_pending"] {
        let refused = insert_move(&catalog, tenant, online, step, true).await;
        assert_eq!(refused.as_deref(), CHECK_VIOLATION, "no abort in {step}");
    }

    let columns = "SELECT replication IS NULL, fence_attempts, verify_mode FROM tenant_moves";
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO tenant_moves (id, tenant_id, from_shard, to_shard, started_by)
         VALUES ($1, $2, 's0', 's1', 'test')",
    )
    .bind(id)
    .bind(tenant)
    .execute(catalog.pool())
    .await
    .unwrap();
    let defaults: (bool, i32, String) = sqlx::query_as(columns)
        .fetch_one(catalog.pool())
        .await
        .unwrap();
    assert_eq!(defaults, (true, 0, "full".to_owned()), "a fenced move's");
    for change in [
        "verify_mode = 'incremental'",
        "replication = '{}'",
        "fence_attempts = -1",
    ] {
        let sql = format!("UPDATE tenant_moves SET {change} WHERE id = '{id}'");
        let err = catalog
            .pool()
            .execute(sqlx::AssertSqlSafe(sql))
            .await
            .unwrap_err();
        let code = err
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code);
        assert_eq!(code.as_deref(), CHECK_VIOLATION, "{change}");
    }
    let online_columns = format!(
        "UPDATE tenant_moves SET mode = 'online', verify_mode = 'incremental',
                replication = '{{\"name\": \"rd_move_x\"}}', fence_attempts = 2
         WHERE id = '{id}'"
    );
    catalog
        .pool()
        .execute(sqlx::AssertSqlSafe(online_columns))
        .await
        .unwrap();
    catalog.pool().close().await;
}
