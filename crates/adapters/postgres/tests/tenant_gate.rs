//! The shard's tenant gate (migrations 1105 to 1108, decisions T5 and T13): the residency
//! back-fill, `rustdrive_enter_tenant` and `rustdrive_gate_tenant` with their shared lock, and
//! the shard identity claim. The SQL functions only; the unit of work that calls them is
//! W2-GATE's.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role that may create databases); skipped otherwise.
//! Each test runs in its own fresh database, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::time::Duration;

use rustdrive_postgres::{Database, DbSettings, MIGRATOR};
use sqlx::migrate::Migrator;
use sqlx::{Connection, PgConnection, Postgres, Transaction};
use uuid::Uuid;

/// The migrations this stream adds.
const GATE: [i64; 4] = [1105, 1106, 1107, 1108];

/// The gate lock's advisory namespace (0x52440005).
const GATE_NAMESPACE: i32 = 0x5244_0005;

/// A fresh database without any migration, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    url: String,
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
                let mut admin = PgConnection::connect(&url).await.unwrap();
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

async fn empty_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_gate_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = PgConnection::connect(&admin_url).await.unwrap();
    // `name` is a fixed prefix plus digits and underscores, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    let db = Database::connect_lazy(&DbSettings {
        url: url.clone(),
        max_connections: 8,
    })
    .unwrap();
    Some(TestDb {
        db,
        url,
        admin_url,
        name,
    })
}

async fn migrated_db() -> Option<TestDb> {
    let db = empty_db().await?;
    db.migrate().await.unwrap();
    Some(db)
}

/// The embedded migrations below `version`: the schema an earlier release left.
fn migrator_before(version: i64) -> Migrator {
    let kept = MIGRATOR.iter().filter(|m| m.version < version).cloned();
    Migrator::with_migrations(kept.collect())
}

async fn seed_tenant(db: &Database) -> Uuid {
    let id = Uuid::new_v4();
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

async fn set_residency(db: &Database, tenant: Uuid, state: &str, epoch: i64) {
    sqlx::query(
        "INSERT INTO tenant_residency (tenant_id, state, epoch) VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id) DO UPDATE SET state = $2, epoch = $3, changed_at = now()",
    )
    .bind(tenant)
    .bind(state)
    .bind(epoch)
    .execute(db.pool())
    .await
    .unwrap();
}

async fn residency(db: &Database, tenant: Uuid) -> Option<(String, i64)> {
    sqlx::query_as("SELECT state, epoch FROM tenant_residency WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_optional(db.pool())
        .await
        .unwrap()
}

fn sqlstate(e: &sqlx::Error) -> String {
    e.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map_or_else(|| e.to_string(), std::borrow::Cow::into_owned)
}

/// Enters `tenant` at `epoch` in `tx`: the residency state, or the SQLSTATE of the refusal.
async fn enter(
    tx: &mut Transaction<'static, Postgres>,
    tenant: Uuid,
    epoch: i64,
) -> Result<String, String> {
    sqlx::query_scalar("SELECT rustdrive_enter_tenant($1, $2)")
        .bind(tenant)
        .bind(epoch)
        .fetch_one(&mut **tx)
        .await
        .map_err(|e| sqlstate(&e))
}

/// A write of `tenant`'s data: a group, the simplest tenant-scoped row.
async fn write(tx: &mut Transaction<'static, Postgres>, tenant: Uuid) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO groups (tenant_id, id, name, created_by) VALUES ($1, $2, $2::text, 'a')",
    )
    .bind(tenant)
    .bind(Uuid::new_v4())
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(|e| sqlstate(&e))
}

async fn gate(db: &Database, tenant: Uuid, allow_fenced: bool) -> bool {
    let mut tx = db.pool().begin().await.unwrap();
    let open: bool = sqlx::query_scalar("SELECT rustdrive_gate_tenant($1, $2)")
        .bind(tenant)
        .bind(allow_fenced)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    open
}

/// Takes `tenant`'s gate lock exclusively on `conn`, as a move's fence does, waiting at most
/// `wait`; the SQLSTATE when it could not.
async fn fence_lock(conn: &mut PgConnection, tenant: Uuid, wait: Duration) -> Result<(), String> {
    let timeout = format!("SET lock_timeout = '{}ms'", wait.as_millis());
    sqlx::query(sqlx::AssertSqlSafe(timeout))
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("SELECT pg_advisory_lock($1, rustdrive_tenant_lock_key($2))")
        .bind(GATE_NAMESPACE)
        .bind(tenant)
        .execute(&mut *conn)
        .await
        .map(|_| ())
        .map_err(|e| sqlstate(&e))
}

async fn fence_unlock(conn: &mut PgConnection, tenant: Uuid) {
    sqlx::query("SELECT pg_advisory_unlock($1, rustdrive_tenant_lock_key($2))")
        .bind(GATE_NAMESPACE)
        .bind(tenant)
        .execute(&mut *conn)
        .await
        .unwrap();
}

macro_rules! db_or_skip {
    ($db:expr) => {
        match $db.await {
            Some(db) => db,
            None => {
                eprintln!("RUSTDRIVE_TEST_DATABASE_URL unset: skipped");
                return;
            }
        }
    };
}

#[tokio::test]
async fn residency_is_back_filled_over_phase_7_data_and_a_second_run_applies_nothing() {
    let db = db_or_skip!(empty_db());
    migrator_before(GATE[0]).run(db.pool()).await.unwrap();
    let (a, b) = (seed_tenant(&db).await, seed_tenant(&db).await);
    let applied = db.migrate().await.unwrap();
    for version in GATE {
        assert!(applied.contains(&version), "{version} applied: {applied:?}");
    }
    for tenant in [a, b] {
        assert_eq!(residency(&db, tenant).await, Some(("active".into(), 1)));
    }
    assert!(
        db.migrate().await.unwrap().is_empty(),
        "nothing left to apply"
    );
    // The gate admits the back-filled tenants at once.
    let mut tx = db.pool().begin().await.unwrap();
    assert_eq!(enter(&mut tx, a, 1).await.as_deref(), Ok("active"));
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn a_new_tenant_is_resident_but_an_import_stays_importing() {
    let db = db_or_skip!(migrated_db());
    let created = seed_tenant(&db).await;
    assert_eq!(residency(&db, created).await, Some(("active".into(), 1)));
    // A move sets the destination `importing` before the tenant's rows arrive.
    let imported = Uuid::new_v4();
    set_residency(&db, imported, "importing", 2).await;
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-moved', 'Org', 'moved', 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(imported)
    .execute(db.pool())
    .await
    .unwrap();
    assert_eq!(
        residency(&db, imported).await,
        Some(("importing".into(), 2))
    );
}

#[tokio::test]
async fn an_active_tenant_enters_and_writes_at_its_epoch_or_an_older_one() {
    let db = db_or_skip!(migrated_db());
    let tenant = seed_tenant(&db).await;
    set_residency(&db, tenant, "active", 3).await;
    for epoch in [1, 3] {
        let mut tx = db.pool().begin().await.unwrap();
        assert_eq!(enter(&mut tx, tenant, epoch).await.as_deref(), Ok("active"));
        let bound: String = sqlx::query_scalar("SELECT current_setting('rustdrive.tenant')")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(bound, tenant.to_string());
        write(&mut tx, tenant).await.unwrap();
        tx.commit().await.unwrap();
    }
    // A newer epoch than the shard holds means the catalog moved the tenant elsewhere.
    let mut tx = db.pool().begin().await.unwrap();
    assert_eq!(enter(&mut tx, tenant, 4).await, Err("RD001".into()));
}

#[tokio::test]
async fn a_fenced_tenant_reads_but_its_first_write_is_refused() {
    let db = db_or_skip!(migrated_db());
    let tenant = seed_tenant(&db).await;
    set_residency(&db, tenant, "fenced", 1).await;
    let mut tx = db.pool().begin().await.unwrap();
    assert_eq!(enter(&mut tx, tenant, 1).await.as_deref(), Ok("fenced"));
    let groups: i64 = sqlx::query_scalar("SELECT count(*) FROM groups WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(groups, 0, "reads proceed");
    assert_eq!(
        write(&mut tx, tenant).await,
        Err("25006".into()),
        "tenant_moving"
    );
}

/// Runs `sql` (binding `tenant`) as `role` in a rolled-back transaction: the SQLSTATE of a
/// failure.
async fn as_role(db: &Database, role: &str, sql: &'static str, tenant: Uuid) -> Result<(), String> {
    let mut tx = db.pool().begin().await.unwrap();
    // `role` is one of the fixed role names below.
    sqlx::query(sqlx::AssertSqlSafe(format!("SET LOCAL ROLE {role}")))
        .execute(&mut *tx)
        .await
        .unwrap();
    let result = sqlx::query(sql).bind(tenant).execute(&mut *tx).await;
    tx.rollback().await.unwrap();
    result.map(|_| ()).map_err(|e| sqlstate(&e))
}

/// The gate runs with the caller's rights, so the roles nodes connect as must read what it
/// reads: the audit writer (a drain task, `database.audit_url`) and the API.
#[tokio::test]
async fn the_audit_writer_and_the_api_roles_pass_the_gate() {
    let db = db_or_skip!(empty_db());
    migrator_before(1108).run(db.pool()).await.unwrap();
    let tenant = seed_tenant(&db).await;
    let gate_sql = "SELECT rustdrive_gate_tenant($1, true)";
    let refused = as_role(&db, "rustdrive_audit_writer", gate_sql, tenant).await;
    assert_eq!(refused, Err("42501".into()), "before 1108");
    db.migrate().await.unwrap();
    let writer = [
        gate_sql,
        "SELECT * FROM rustdrive_shard_identity() WHERE $1::uuid IS NOT NULL",
    ];
    for sql in writer {
        as_role(&db, "rustdrive_audit_writer", sql, tenant)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let api = [
        "SELECT rustdrive_enter_tenant($1, 1)",
        "SELECT rustdrive_gate_tenant($1, false)",
        // A new tenant's residency row comes from the `tenants` trigger, as the API's role.
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         SELECT gen_random_uuid(), 'org-api', 'Org', 'apiorg', 'k', '\\x00', '\\x00', '\\x00'
         WHERE $1::uuid IS NOT NULL",
    ];
    for sql in api {
        as_role(&db, "rustdrive_api", sql, tenant)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

#[tokio::test]
async fn importing_departed_and_unknown_tenants_are_refused() {
    let db = db_or_skip!(migrated_db());
    let tenant = seed_tenant(&db).await;
    for state in ["importing", "departed"] {
        set_residency(&db, tenant, state, 1).await;
        let mut tx = db.pool().begin().await.unwrap();
        assert_eq!(
            enter(&mut tx, tenant, 1).await,
            Err("RD001".into()),
            "{state}"
        );
    }
    let mut tx = db.pool().begin().await.unwrap();
    assert_eq!(enter(&mut tx, Uuid::new_v4(), 1).await, Err("RD001".into()));
}

#[tokio::test]
async fn shard_writers_pass_the_gate_for_active_tenants_and_drains_for_fenced_ones() {
    let db = db_or_skip!(migrated_db());
    let tenant = seed_tenant(&db).await;
    assert!(gate(&db, tenant, false).await, "active");
    set_residency(&db, tenant, "fenced", 1).await;
    assert!(!gate(&db, tenant, false).await, "fenced, not a drain task");
    assert!(gate(&db, tenant, true).await, "fenced, drain task");
    for state in ["importing", "departed"] {
        set_residency(&db, tenant, state, 1).await;
        assert!(!gate(&db, tenant, true).await, "{state}");
    }
    assert!(!gate(&db, Uuid::new_v4(), true).await, "unknown");
}

#[tokio::test]
async fn transactions_of_one_tenant_never_wait_on_each_other() {
    let db = db_or_skip!(migrated_db());
    let tenant = seed_tenant(&db).await;
    let mut first = db.pool().begin().await.unwrap();
    enter(&mut first, tenant, 1).await.unwrap();
    // The first still holds its shared lock; the second takes its own at once.
    let mut second = db.pool().begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '1s'")
        .execute(&mut *second)
        .await
        .unwrap();
    let entered = tokio::time::timeout(Duration::from_secs(5), enter(&mut second, tenant, 1));
    assert_eq!(entered.await.unwrap().as_deref(), Ok("active"));
    write(&mut second, tenant).await.unwrap();
    second.commit().await.unwrap();
    first.commit().await.unwrap();
}

#[tokio::test]
async fn the_fence_waits_for_open_transactions_and_holds_new_ones_back() {
    let db = db_or_skip!(migrated_db());
    let tenant = seed_tenant(&db).await;
    let other = seed_tenant(&db).await;
    let mut fence = PgConnection::connect(&db.url).await.unwrap();
    let mut open = db.pool().begin().await.unwrap();
    enter(&mut open, tenant, 1).await.unwrap();
    // A shared holder keeps the exclusive lock out.
    let refused = fence_lock(&mut fence, tenant, Duration::from_millis(200)).await;
    assert_eq!(refused, Err("55P03".into()), "lock_not_available");
    open.commit().await.unwrap();
    fence_lock(&mut fence, tenant, Duration::from_secs(5))
        .await
        .unwrap();
    // While the fence holds it, a new transaction of the tenant waits; another tenant's does
    // not.
    let mut held = db.pool().begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *held)
        .await
        .unwrap();
    assert_eq!(enter(&mut held, tenant, 1).await, Err("55P03".into()));
    let mut free = db.pool().begin().await.unwrap();
    assert_eq!(enter(&mut free, other, 1).await.as_deref(), Ok("active"));
    free.rollback().await.unwrap();
    fence_unlock(&mut fence, tenant).await;
    let mut after = db.pool().begin().await.unwrap();
    assert_eq!(enter(&mut after, tenant, 1).await.as_deref(), Ok("active"));
}

#[tokio::test]
async fn a_database_claims_one_shard_identity_for_good() {
    let db = db_or_skip!(migrated_db());
    let identity = |db: &Database| {
        let pool = db.pool().clone();
        async move {
            sqlx::query_as::<_, (Option<String>, Option<Uuid>)>(
                "SELECT shard_id, installation_id FROM rustdrive_shard_identity()",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let claim = |shard: &'static str, installation: Uuid| {
        let pool = db.pool().clone();
        async move {
            sqlx::query("SELECT rustdrive_claim_shard_identity($1, $2)")
                .bind(shard)
                .bind(installation)
                .execute(&pool)
                .await
                .map(|_| ())
                .map_err(|e| sqlstate(&e))
        }
    };
    assert_eq!(
        identity(&db).await,
        (None, None),
        "unclaimed before phase 8 tools run"
    );
    let installation = Uuid::new_v4();
    claim("s1", installation).await.unwrap();
    claim("s1", installation).await.unwrap();
    assert_eq!(identity(&db).await, (Some("s1".into()), Some(installation)));
    assert_eq!(claim("s0", installation).await, Err("RD002".into()));
    assert_eq!(claim("s1", Uuid::new_v4()).await, Err("RD002".into()));
    assert_eq!(claim("S1", installation).await, Err("22023".into()));
}
