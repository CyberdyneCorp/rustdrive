//! Shared by the tenant-move tests (`move_manifest.rs`, `tenant_copy.rs`, `departed_purge.rs`):
//! fresh shard databases, the mover over them with the production roles, and a tenant seeded
//! with a row in every table a move copies (`every_kind.sql`). The tenant-isolation sweep's
//! two-shard stack adds the same rows to its tenant A, so the copy of that sweep-seeded tenant
//! (`crates/client/tests/tenant_isolation/copy.rs`) runs over every kind of row too (the sweep
//! itself probes only what A's users created through the API);
//! `empty_tables` asserts the seed covers every copied table, so a table added without a seed
//! row fails `tenant_copy.rs`.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser: the tests switch to the group roles
//! `rustdrive_api` and `rustdrive_audit_writer` with `SET ROLE`); the tests skip without it.
#![allow(dead_code, reason = "each test binary uses a part of this module")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use ed25519_dalek::{Signer, SigningKey};
use rustdrive_application::AppError;
use rustdrive_application::audit::{AuditWriter, CheckpointPolicy, WriterSettings};
use rustdrive_application::fakes::{FakeKms, FakeSingletonLock};
use rustdrive_application::ports::Kms;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::kms::{KeyMaterial, KmsKeyId};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::moves::{MoverShard, PgTenantMover, manifest};
use rustdrive_postgres::{Database, DbSettings, PgAuditLog};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, Executor, PgConnection, PgPool};
use uuid::Uuid;

/// The checkpoint signing key the seed's audit writer uses.
pub const KEY: &str = "audit-key";

/// A fresh, migrated database, dropped again when the test ends (pass or fail).
pub struct TestDb {
    pub db: Database,
    pub url: String,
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

/// A fresh database without migrations; `None` without `RUSTDRIVE_TEST_DATABASE_URL`.
pub async fn empty_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok()?;
    let name = format!(
        "rd_test_moves_{}_{}_{}",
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

/// A fresh database with every shard migration applied.
pub async fn shard_db() -> Option<TestDb> {
    let db = empty_db().await?;
    db.migrate().await.unwrap();
    Some(db)
}

pub fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

pub fn tenant(n: u128) -> TenantId {
    TenantId::from_uuid(Uuid::from_u128(n))
}

/// A pool on `url` whose sessions act as `role` (a group role of migration 0100), as the
/// production login users do.
async fn pool_as(url: &str, role: &'static str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                conn.execute(sqlx::AssertSqlSafe(format!("SET ROLE {role}")))
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap()
}

/// `db` as the mover reaches a shard: the API role and the audit writer role.
pub async fn mover_shard(db: &TestDb) -> MoverShard {
    MoverShard {
        api: pool_as(&db.url, "rustdrive_api").await,
        audit: pool_as(&db.url, "rustdrive_audit_writer").await,
    }
}

/// The mover over `shards`, with `retention`.
pub async fn mover(shards: &[(&str, &TestDb)], retention: Duration) -> PgTenantMover {
    let mut map = BTreeMap::new();
    for (id, db) in shards {
        map.insert(shard(id), mover_shard(db).await);
    }
    PgTenantMover::new(map, retention)
}

pub async fn execute(db: &Database, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(db.pool())
        .await
        .unwrap();
}

/// Sets `tenant`'s residency on `db` (inserting it when missing), optionally `ago` back, as
/// the schema owner, whom migration 1121's transition rules do not bind: a `departed` tenant
/// left `ago` ago.
pub async fn set_residency(db: &Database, tenant: TenantId, state: &str, ago: Duration) {
    sqlx::query(
        "INSERT INTO tenant_residency (tenant_id, state, changed_at)
         VALUES ($1, $2, now() - make_interval(secs => $3))
         ON CONFLICT (tenant_id) DO UPDATE
         SET state = $2, changed_at = EXCLUDED.changed_at,
             departed_at = CASE WHEN $2 = 'departed' THEN EXCLUDED.changed_at
                                ELSE tenant_residency.departed_at END",
    )
    .bind(tenant.as_uuid())
    .bind(state)
    .bind(ago.as_secs_f64())
    .execute(db.pool())
    .await
    .unwrap();
}

/// A connection to `db` acting as `rustdrive_api`, as the API and worker nodes do. Detached
/// from the pool, so the role never leaks into another test query.
pub async fn api_conn(db: &Database) -> PgConnection {
    let mut conn = db.pool().acquire().await.unwrap().detach();
    conn.execute("SET ROLE rustdrive_api").await.unwrap();
    conn
}

/// The SQLSTATE `sql` fails with on `conn`, `None` when it succeeds.
pub async fn sqlstate(conn: &mut PgConnection, sql: &str) -> Option<String> {
    let err = sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(conn)
        .await
        .err()?;
    err.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .map(std::borrow::Cow::into_owned)
}

/// How many rows of `tenant` `table` holds on `db`.
pub async fn count(db: &Database, table: &str, tenant: TenantId) -> i64 {
    let key = manifest::entry_of(table).map_or("tenant_id", |e| e.key());
    let sql = format!("SELECT count(*) FROM {table} WHERE {key} = $1");
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(tenant.as_uuid())
        .fetch_one(db.pool())
        .await
        .unwrap()
}

/// The tenant tables of the manifest that hold no row of `tenant` on `db`.
pub async fn empty_tables(db: &Database, tenant: TenantId) -> Vec<&'static str> {
    let mut empty = Vec::new();
    for entry in manifest::MANIFEST.iter().filter(|e| e.copied()) {
        if count(db, entry.table, tenant).await == 0 {
            empty.push(entry.table);
        }
    }
    empty
}

/// The tenant tables of the manifest (`none` rules aside) that still hold rows of `tenant`.
pub async fn tables_with_rows(db: &Database, tenant: TenantId) -> Vec<&'static str> {
    let mut left = Vec::new();
    for entry in manifest::MANIFEST
        .iter()
        .filter(|e| e.rule != manifest::Rule::None)
    {
        if count(db, entry.table, tenant).await > 0 {
            left.push(entry.table);
        }
    }
    left
}

/// A KMS that really signs with Ed25519 (`FakeKms` does not), so checkpoints verify.
#[derive(Debug)]
pub struct Ed25519Kms(SigningKey);

#[async_trait]
impl Kms for Ed25519Kms {
    async fn wrap(&self, key: &KmsKeyId, plaintext: &KeyMaterial) -> Result<Vec<u8>, AppError> {
        FakeKms.wrap(key, plaintext).await
    }

    async fn unwrap(&self, key: &KmsKeyId, wrapped: &[u8]) -> Result<KeyMaterial, AppError> {
        FakeKms.unwrap(key, wrapped).await
    }

    async fn random(&self, len: usize) -> Result<KeyMaterial, AppError> {
        FakeKms.random(len).await
    }

    async fn sign(&self, _key: &KmsKeyId, message: &[u8]) -> Result<Vec<u8>, AppError> {
        Ok(self.0.sign(message).to_bytes().to_vec())
    }

    async fn public_key(&self, _key: &KmsKeyId) -> Result<Vec<u8>, AppError> {
        Ok(self.0.verifying_key().to_bytes().to_vec())
    }
}

pub fn kms() -> Arc<Ed25519Kms> {
    Arc::new(Ed25519Kms(SigningKey::from_bytes(&[7; 32])))
}

/// Chains every queued audited event of `db` (signing a checkpoint every 5 entries).
pub async fn chain(db: &Database) {
    let writer = AuditWriter::new(
        Arc::new(PgAuditLog::new(db)),
        Arc::new(FakeSingletonLock::default()),
        kms(),
        Arc::new(SystemClock),
        WriterSettings {
            batch: 5,
            checkpoints: CheckpointPolicy {
                every_entries: 5,
                every: Duration::from_hours(1),
            },
            signing_key: KmsKeyId(KEY.into()),
        },
    );
    while writer.tick().await.unwrap().appended > 0 {}
}

/// Seeds `tenant` on `db` with a row in every table a move copies, `events` audited events
/// among them, and chains its audit log.
pub async fn seed(db: &Database, tenant: TenantId, events: usize) {
    let sql = SEED
        .replace("{tenant}", &tenant.as_uuid().to_string())
        .replace("{events}", &events.to_string());
    execute(db, &sql).await;
    chain(db).await;
}

/// One tenant with every kind of row (`every_kind.sql`, shared with the tenant-isolation
/// sweep's two-shard stack).
const SEED: &str = include_str!("every_kind.sql");
