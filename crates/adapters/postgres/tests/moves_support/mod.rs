//! Shared by the tenant-move tests (`move_manifest.rs`, `tenant_copy.rs`, `departed_purge.rs`):
//! fresh shard databases, the mover over them with the production roles, and a tenant seeded
//! with a row in every table a move copies. The seed is written here in SQL, not taken from
//! the isolation sweep (W2-ISOLATION, a sibling stream); `empty_tables` asserts it covers every
//! copied table, so a table added without a seed row fails `tenant_copy.rs`.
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

/// One tenant with every kind of row, in one transaction (the deferred keys between drives
/// and nodes, nodes and versions, sites and snapshots hold at commit). Values that must be
/// unique per database (organization, short ID, tokens, key ID, site slug) derive from the
/// tenant ID.
const SEED: &str = r#"
DO $seed$
DECLARE
    t uuid := '{tenant}';
    tag text := replace(t::text, '-', '');
    d uuid := gen_random_uuid();
    root uuid := gen_random_uuid();
    folder uuid := gen_random_uuid();
    file uuid := gen_random_uuid();
    v uuid := gen_random_uuid();
    b uuid := gen_random_uuid();
    g uuid := gen_random_uuid();
    lbl uuid := gen_random_uuid();
    c1 uuid := gen_random_uuid();
    c2 uuid := gen_random_uuid();
    fr uuid := gen_random_uuid();
    mu uuid := gen_random_uuid();
    ws uuid := gen_random_uuid();
    wd uuid := gen_random_uuid();
    hc uuid := gen_random_uuid();
    hb uuid := gen_random_uuid();
    site uuid := gen_random_uuid();
    snap uuid := gen_random_uuid();
BEGIN
    INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                         locator_secret_wrapped, object_secret_wrapped)
    VALUES (t, 'org-' || tag, 'Org', tag, 'k', '\x01', '\x02', '\x03');
    INSERT INTO tenant_keks (tenant_id, version, wrapped, kms_key_id, state) VALUES
        (t, 1, '\x11', 'k', 'retired'), (t, 2, '\x12', 'k', 'active');
    INSERT INTO key_rotations (tenant_id, id, from_version, to_version, state, started_by)
    VALUES (t, gen_random_uuid(), 1, 2, 'completed', 'admin');
    INSERT INTO tenant_users (tenant_id, subject_id) VALUES (t, 'alice'), (t, 'bob');
    INSERT INTO tenant_credits (tenant_id, balance) VALUES (t, 90);
    INSERT INTO credit_ledger (tenant_id, kind, amount) VALUES (t, 'grant', 100);
    INSERT INTO credit_ledger (tenant_id, kind, amount, ref_kind, ref_id)
    VALUES (t, 'reserve', 10, 'arweave_archive', gen_random_uuid());
    INSERT INTO tenant_egress (tenant_id, allowlist, updated_by)
    VALUES (t, '{example.com}', 'admin');
    INSERT INTO groups (tenant_id, id, name, created_by) VALUES (t, g, 'team', 'alice');
    INSERT INTO group_members (tenant_id, group_id, subject_id, added_by)
    VALUES (t, g, 'bob', 'alice');
    INSERT INTO blobs (tenant_id, id, locator, object_key, size, refcount, wrapped_dek,
                       kek_version, cipher, segment_size)
    VALUES (t, b, '\x0a', 't/' || tag || '/blob', 3, 1, '\x0b', 2, 'xchacha20poly1305', 65536);

    INSERT INTO drives (tenant_id, id, kind, name, root_id, created_by, slug)
    VALUES (t, d, 'shared', 'Team', root, 'alice', 'team');
    INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, created_by)
    VALUES (t, root, d, NULL, 'folder', 'root', 'root', 0, 'alice'),
           (t, folder, d, root, 'folder', 'docs', 'root.docs', 1, 'alice');
    INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth, mime_type,
                       size, current_version_id, created_by)
    VALUES (t, file, d, folder, 'file', 'a.txt', 'root.docs.a', 2, 'text/plain', 3, v, 'alice');
    INSERT INTO versions (tenant_id, id, node_id, number, blob_id, size, mime_type, created_by)
    VALUES (t, v, file, 1, b, 3, 'text/plain', 'alice');
    INSERT INTO drive_members (tenant_id, drive_id, subject_id, role, added_by)
    VALUES (t, d, 'alice', 'organizer', 'alice');
    INSERT INTO node_stars (tenant_id, subject_id, node_id) VALUES (t, 'alice', file);
    INSERT INTO permissions (tenant_id, id, node_id, subject_kind, subject_id, role, granted_by)
    VALUES (t, gen_random_uuid(), folder, 'user', 'bob', 'editor', 'alice');
    INSERT INTO share_index (tenant_id, subject_kind, subject_id, node_id, role, shared_by)
    VALUES (t, 'user', 'bob', folder, 'editor', 'alice');
    INSERT INTO share_links (tenant_id, id, drive_id, node_id, role, token_hash, created_by)
    VALUES (t, gen_random_uuid(), d, file, 'view', sha256(convert_to(tag || 'link', 'UTF8')),
            'alice');
    INSERT INTO file_requests (tenant_id, id, drive_id, folder_id, title, token_hash,
                               allowed_mime_types, created_by)
    VALUES (t, fr, d, folder, 'Drop', sha256(convert_to(tag || 'request', 'UTF8')),
            '{text/plain}', 'alice');
    INSERT INTO file_request_uploads (tenant_id, id, request_id, node_id, uploader_name, size)
    VALUES (t, gen_random_uuid(), fr, file, 'guest', 3);
    INSERT INTO metadata_schemas (tenant_id, namespace, version, schema, created_by)
    VALUES (t, 'acme.doc', 1, '{"type":"object"}', 'alice');
    INSERT INTO metadata (tenant_id, node_id, namespace, doc, schema_version, updated_by)
    VALUES (t, file, 'acme.doc', '{"a":1}', 1, 'alice');
    INSERT INTO labels (tenant_id, id, name, color, created_by)
    VALUES (t, lbl, 'urgent', '#ff0000', 'alice');
    INSERT INTO node_labels (tenant_id, node_id, label_id, added_by)
    VALUES (t, file, lbl, 'alice');
    INSERT INTO annotations (tenant_id, id, node_id, version_id, anchor, body, author)
    VALUES (t, gen_random_uuid(), file, v, '{"type":"page","page":1}', '{"text":"x"}', 'bob');
    INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
    VALUES (t, c1, file, c1, NULL, 'bob', 'hi');
    INSERT INTO comments (tenant_id, id, node_id, thread_id, parent_id, author, body)
    VALUES (t, c2, file, c1, c1, 'alice', 'reply');
    INSERT INTO comment_mentions (tenant_id, comment_id, node_id, subject_id)
    VALUES (t, c1, file, 'alice');
    INSERT INTO access_keys (key_id, tenant_id, subject_id, kind, label, password_hash)
    VALUES ('RDK' || translate(upper(substr(md5(tag), 1, 17)), '0189', 'WXYZ'), t, 'alice',
            'webdav', 'dav', 'hash');
    INSERT INTO bucket_aliases (tenant_id, name, node_id, created_by)
    VALUES (t, 'docs-bucket', folder, 'alice');
    INSERT INTO dav_locks (tenant_id, token, node_id, owner_id, scope, depth, expires_at)
    VALUES (t, 'urn:uuid:' || gen_random_uuid(), file, 'alice', 'exclusive', '0',
            now() + interval '1 hour');
    INSERT INTO s3_multipart_uploads (tenant_id, id, root_id, object_key, dek_wrapped,
                                      kek_version, created_by, expires_at)
    VALUES (t, mu, folder, 'big.bin', '\x21', 2, 'alice', now() + interval '1 day');
    INSERT INTO s3_multipart_parts (tenant_id, upload_id, part_number, size, etag, staging_key)
    VALUES (t, mu, 1, 3, 'etag', 't/' || tag || '/staging/1');
    INSERT INTO s3_multipart_orphans (tenant_id, staging_key)
    VALUES (t, 't/' || tag || '/staging/old');
    INSERT INTO uploads (tenant_id, id, created_by, target_kind, parent_id, name, mime_type,
                         length, staging_key, wrapped_dek, kek_version, cipher, sealed_state,
                         expires_at)
    VALUES (t, gen_random_uuid(), 'alice', 'new_file', folder, 'b.txt', 'text/plain', 10,
            't/' || tag || '/upload', '\x31', 2, 'xchacha20poly1305', '\x32',
            now() + interval '1 day');
    INSERT INTO jobs (tenant_id, id, kind, max_attempts) VALUES (t, gen_random_uuid(), 'scan', 3);
    INSERT INTO idempotency_keys (tenant_id, actor_id, key, request_hash, status, content_type,
                                  body, expires_at)
    VALUES (t, 'alice', 'k1', '\x41', 201, 'application/json', '\x7b7d',
            now() + interval '1 day');

    INSERT INTO events (tenant_id, drive_id, node_id, actor_id, kind, payload)
    VALUES (t, d, file, 'alice', 'file.created', '{"name":"a.txt"}');
    FOR i IN 1..{events} LOOP
        INSERT INTO events (tenant_id, actor_id, kind, payload, audited)
        VALUES (t, 'eve', 'authz.denied', jsonb_build_object('target', 'n-' || i), true);
    END LOOP;

    INSERT INTO webhook_subscriptions (tenant_id, id, owner_id, target_url, secret_sealed,
                                       kek_version, start_seq)
    VALUES (t, ws, 'alice', 'https://hooks.example.com/in', '\x51', 2, 0);
    INSERT INTO webhook_deliveries (tenant_id, id, subscription_id, event_seq, event_kind,
                                    generation, webhook_id, state)
    VALUES (t, wd, ws, 1, 'file.created', 0, 'msg_' || encode(sha256(convert_to(tag, 'UTF8')), 'hex'),
            'delivered');
    INSERT INTO webhook_attempts (tenant_id, delivery_id, attempt, status, response_code)
    VALUES (t, wd, 1, 'succeeded', 200);
    INSERT INTO hook_components (tenant_id, id, name, version, sha256, wit_version, size, wasm,
                                 created_by)
    VALUES (t, hc, 'scan', 1, encode(sha256('\x00'), 'hex'), '1.0', 1, '\x00', 'alice');
    INSERT INTO hook_bindings (tenant_id, id, component_id, trigger, folder_id)
    VALUES (t, hb, hc, 'pre_commit', folder);
    INSERT INTO hook_runs (tenant_id, id, binding_id, component_id, trigger, outcome)
    VALUES (t, gen_random_uuid(), hb, hc, 'pre_commit', 'accepted');
    INSERT INTO ipfs_pins (tenant_id, id, node_id, version_id, blob_id, requested_by)
    VALUES (t, gen_random_uuid(), file, v, b, 'alice');
    INSERT INTO ipfs_remote_pinning (tenant_id, endpoint, token_sealed, kek_version, updated_by)
    VALUES (t, 'https://pin.example.com', '\x61', 2, 'admin');
    INSERT INTO arweave_archives (tenant_id, id, node_id, version_id, blob_id, mode, cost,
                                  requested_by)
    VALUES (t, gen_random_uuid(), file, v, b, 'anchor', 10, 'alice');
    INSERT INTO confirmation_tokens (tenant_id, token_hash, actor, action, target, params_hash,
                                     expires_at)
    VALUES (t, sha256(convert_to(tag || 'confirm', 'UTF8')), 'alice', 'site.publish', folder,
            sha256('\x00'), now() + interval '10 minutes');
    INSERT INTO sites (tenant_id, id, folder_id, slug, target, state, current_snapshot_id,
                       published_by)
    VALUES (t, site, folder, 's' || right(tag, 12), 'rustdrive', 'published', snap, 'alice');
    INSERT INTO site_snapshots (tenant_id, id, site_id, file_count, total_bytes, created_by)
    VALUES (t, snap, site, 1, 3, 'alice');
    INSERT INTO site_snapshot_files (tenant_id, snapshot_id, path, node_id, version_id, blob_id,
                                     size, mime_type)
    VALUES (t, snap, 'index.html', file, v, b, 3, 'text/html');
    INSERT INTO rebac_backfill_progress (tenant_id, step, done) VALUES (t, 'nodes', true);
    INSERT INTO audit_anchoring (tenant_id, enabled) VALUES (t, true);
    INSERT INTO audit_anchors (tenant_id, checkpoint_seq) VALUES (t, 5);
    INSERT INTO audit_verify_progress (tenant_id, status) VALUES (t, 'ok');
    INSERT INTO relationship_outbox (tenant_id, payload, state, delivered_at, objects)
    VALUES (t, '{}', 'delivered', now(), '{drive:x}');
    -- Pending entries (nothing delivers them without a graph), in their delivery order.
    INSERT INTO relationship_outbox (tenant_id, payload, objects)
    VALUES (t, '{"n": 1}', '{drive:x}'), (t, '{"n": 2}', '{drive:x}'),
           (t, '{"n": 3}', '{drive:x}');
    INSERT INTO blob_orphan_sightings (tenant_id, object_key, first_seen_at, last_seen_at)
    VALUES (t, 't/' || tag || '/stray', now(), now());
END
$seed$;
"#;
