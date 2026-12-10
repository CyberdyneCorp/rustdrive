//! The catalog database (phase 8, tasks 1.4, 2.1, 2.3): its migrations beside and apart from a
//! shard, `PgTenantDirectory` against the directory contract, `short_id` and `org_id`
//! uniqueness across shards, and the placement cache invalidated by `rustdrive_placements`
//! notifications from another connection pool (another process, as far as the catalog sees).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise.
//! `RUSTDRIVE_TEST_CATALOG_DATABASE_URL` optionally names a second server for the catalog in
//! the two-database test (CI's sharding workflow); without it that test uses a second database
//! on the first server. Each test runs in fresh databases, dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::StreamExt;
use rustdrive_application::ports::tenant_directory::{PlacementChange, TenantDirectory};
use rustdrive_application::tenancy::DirectoryCache;
use rustdrive_application::tenancy::directory_contract::{Harness, ScriptedIds, Seed};
use rustdrive_application::{ErrorCode, HealthProbe};
use rustdrive_domain::OrgId;
use rustdrive_domain::shard::{
    Placement, PlacementEpoch, PlacementPolicy, PlacementState, Shard, ShardId,
};
use rustdrive_postgres::catalog::{CATALOG_MIGRATOR, CATALOG_SCHEMA, CatalogDb, PgTenantDirectory};
use rustdrive_postgres::{Database, DbSettings};
use sqlx::Connection;

/// A database created for one test on the server `admin_url` points at.
#[derive(Debug)]
struct TestDb {
    admin_url: String,
    name: String,
    url: String,
}

impl TestDb {
    async fn create(admin_var: &str) -> Option<Self> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let Ok(admin_url) = std::env::var(admin_var) else {
            eprintln!("skipping: {admin_var} not set");
            return None;
        };
        let name = format!(
            "rd_test_catalog_{}_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        );
        let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
        // `name` is `rd_test_catalog_` plus digits and underscores, so interpolating it is safe.
        sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut admin)
            .await
            .unwrap();
        let (base, _) = admin_url.rsplit_once('/').unwrap();
        let url = format!("{base}/{name}");
        Some(Self {
            admin_url,
            name,
            url,
        })
    }

    fn settings(&self) -> DbSettings {
        DbSettings {
            url: self.url.clone(),
            max_connections: 12,
        }
    }

    fn catalog(&self) -> CatalogDb {
        CatalogDb::connect_lazy(&self.settings()).unwrap()
    }

    fn shard(&self) -> Database {
        Database::connect_lazy(&self.settings()).unwrap()
    }

    async fn drop_db(&self) {
        let mut admin = sqlx::PgConnection::connect(&self.admin_url).await.unwrap();
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut admin)
            .await
            .unwrap();
    }
}

const ADMIN: &str = "RUSTDRIVE_TEST_DATABASE_URL";

/// A migrated, empty catalog in a fresh database.
async fn migrated_catalog() -> Option<(TestDb, CatalogDb)> {
    let db = TestDb::create(ADMIN).await?;
    let catalog = db.catalog();
    catalog.migrate().await.unwrap();
    Some((db, catalog))
}

fn shard_id(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

async fn upsert_placement(catalog: &CatalogDb, p: &Placement) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, epoch, state)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (tenant_id) DO UPDATE
         SET shard_id = EXCLUDED.shard_id, epoch = EXCLUDED.epoch, state = EXCLUDED.state,
             updated_at = now()",
    )
    .bind(p.tenant.as_uuid())
    .bind(p.org.as_str())
    .bind(&p.short_id)
    .bind(p.shard.as_str())
    .bind(p.epoch.0)
    .bind(p.state.as_str())
    .execute(catalog.pool())
    .await
    .map(|_| ())
}

/// The contract's seed over a catalog database, dropped after the case.
#[derive(Debug)]
struct PgSeed {
    db: TestDb,
    catalog: CatalogDb,
    directory: PgTenantDirectory,
}

#[async_trait]
impl Seed for PgSeed {
    async fn add_shard(&self, shard: &Shard) {
        self.directory.register_shard(shard).await.unwrap();
    }

    async fn put_placement(&self, placement: &Placement) {
        upsert_placement(&self.catalog, placement).await.unwrap();
    }

    async fn finish(&self) {
        self.catalog.pool().close().await;
        self.db.drop_db().await;
    }
}

async fn pg_harness() -> Option<Harness> {
    let (db, catalog) = migrated_catalog().await?;
    let ids = Arc::new(ScriptedIds::default());
    let directory = PgTenantDirectory::new(&catalog, ids.clone());
    let seed = Arc::new(PgSeed {
        db,
        catalog,
        directory: directory.clone(),
    });
    Some(Harness::new(Arc::new(directory), ids, seed))
}

mod contract {
    rustdrive_application::tenant_directory_contract_tests!(super::pg_harness());
}

async fn tables_in(pool: &sqlx::PgPool, schema: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = $1 ORDER BY table_name",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .unwrap()
}

const CATALOG_TABLES: [&str; 8] = [
    "_sqlx_migrations",
    "catalog_meta",
    "ipfs_worker_heartbeats",
    "rate_limits",
    "routing_keys",
    "shards",
    "tenant_moves",
    "tenant_placements",
];

#[tokio::test]
async fn the_catalog_migrator_applies_into_an_empty_database_once() {
    let Some(db) = TestDb::create(ADMIN).await else {
        return;
    };
    let catalog = db.catalog();
    let probe = catalog.check().await.unwrap_err();
    assert!(probe.0.contains("pending"), "{}", probe.0);
    assert_eq!(catalog.name(), "catalog");

    let applied = catalog.migrate().await.unwrap();
    let embedded: Vec<i64> = CATALOG_MIGRATOR.iter().map(|m| m.version).collect();
    assert_eq!(applied, embedded);
    assert!(
        embedded
            .iter()
            .all(|v| (1150..=1189).contains(v) || (1240..=1289).contains(v)),
        "{embedded:?}"
    );
    assert_eq!(
        tables_in(catalog.pool(), CATALOG_SCHEMA).await,
        CATALOG_TABLES
    );
    assert_eq!(
        tables_in(catalog.pool(), "public").await,
        Vec::<String>::new()
    );
    assert_eq!(catalog.migrate().await.unwrap(), Vec::<i64>::new());
    assert!(catalog.status().await.unwrap().is_current());
    catalog.check().await.unwrap();

    catalog.pool().close().await;
    db.drop_db().await;
}

/// The shard's `_sqlx_migrations` rows, as text, to compare before and after.
async fn shard_history(shard: &Database) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT format('%s %s %s %s', version, encode(checksum, 'hex'), installed_on, success)
         FROM public._sqlx_migrations ORDER BY version",
    )
    .fetch_all(shard.pool())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_catalog_migrator_leaves_a_shards_migrations_alone_in_one_database() {
    let Some(db) = TestDb::create(ADMIN).await else {
        return;
    };
    let (shard, catalog) = (db.shard(), db.catalog());
    shard.migrate().await.unwrap();
    let before = shard_history(&shard).await;
    let shard_tables = tables_in(shard.pool(), "public").await;

    assert_ne!(catalog.migrate().await.unwrap(), Vec::<i64>::new());
    assert_eq!(shard_history(&shard).await, before);
    assert_eq!(tables_in(shard.pool(), "public").await, shard_tables);
    assert_eq!(
        tables_in(catalog.pool(), CATALOG_SCHEMA).await,
        CATALOG_TABLES
    );
    // Both are current, and a second run of each applies nothing.
    assert!(shard.status().await.unwrap().is_current());
    assert!(catalog.status().await.unwrap().is_current());
    assert_eq!(shard.migrate().await.unwrap(), Vec::<i64>::new());
    assert_eq!(catalog.migrate().await.unwrap(), Vec::<i64>::new());
    // The shard has no `rate_limits` since 1210 (phase 9, L21); the catalog pool resolves the
    // unqualified name, as the limiter writes it, to the catalog's own table.
    let on_shard: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('public.rate_limits')::text")
            .fetch_one(shard.pool())
            .await
            .unwrap();
    assert_eq!(on_shard, None);
    let schema: String = sqlx::query_scalar(
        "SELECT relnamespace::regnamespace::text FROM pg_class WHERE oid = 'rate_limits'::regclass",
    )
    .fetch_one(catalog.pool())
    .await
    .unwrap();
    assert_eq!(schema, CATALOG_SCHEMA);

    shard.pool().close().await;
    catalog.pool().close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn a_shard_migrated_after_the_catalog_in_one_database_applies_everything() {
    let Some(db) = TestDb::create(ADMIN).await else {
        return;
    };
    let (shard, catalog) = (db.shard(), db.catalog());
    catalog.migrate().await.unwrap();
    let applied = shard.migrate().await.unwrap();
    assert_eq!(applied.len(), rustdrive_postgres::MIGRATOR.iter().count());
    assert!(shard.status().await.unwrap().is_current());
    shard.pool().close().await;
    catalog.pool().close().await;
    db.drop_db().await;
}

/// The catalog in its own database (on a second server when one is configured) and a shard in
/// another: neither holds the other's tables.
#[tokio::test]
async fn the_catalog_and_a_shard_in_two_databases_stay_apart() {
    let Some(shard_db) = TestDb::create(ADMIN).await else {
        return;
    };
    let second = "RUSTDRIVE_TEST_CATALOG_DATABASE_URL";
    let server = if std::env::var(second).is_ok() {
        second
    } else {
        ADMIN
    };
    let catalog_db = TestDb::create(server).await.unwrap();
    let (shard, catalog) = (shard_db.shard(), catalog_db.catalog());
    shard.migrate().await.unwrap();
    catalog.migrate().await.unwrap();

    assert_eq!(
        tables_in(catalog.pool(), "public").await,
        Vec::<String>::new()
    );
    assert_eq!(
        tables_in(shard.pool(), CATALOG_SCHEMA).await,
        Vec::<String>::new()
    );
    assert!(
        tables_in(shard.pool(), "public")
            .await
            .contains(&"tenants".to_owned())
    );
    let directory = PgTenantDirectory::new(&catalog, Arc::new(ScriptedIds::default()));
    directory
        .register_shard(&Shard::open(shard_id("s0")))
        .await
        .unwrap();
    let placement = directory
        .provision(&OrgId::new("acme"), &PlacementPolicy::LeastTenants)
        .await
        .unwrap();
    assert_eq!(placement.shard, shard_id("s0"));

    shard.pool().close().await;
    catalog.pool().close().await;
    shard_db.drop_db().await;
    catalog_db.drop_db().await;
}

/// `url` with its credentials replaced by `user` and `password`.
fn url_as(url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap();
    let (_, host) = rest.rsplit_once('@').unwrap();
    format!("{scheme}://{user}:{password}@{host}")
}

/// Nodes reach the catalog as a member of `rustdrive_api` (1153), not as the schema owner:
/// the directory and the readiness probe work, the migration history stays read-only.
#[tokio::test]
async fn a_rustdrive_api_member_uses_the_catalog_but_cannot_change_its_history() {
    let Some((db, owner)) = migrated_catalog().await else {
        return;
    };
    // `db.name` is `rd_test_catalog_` plus digits and underscores, so the role name is safe.
    let login = format!("{}_api", db.name);
    let create = format!("CREATE ROLE {login} LOGIN PASSWORD 'catalog-test' IN ROLE rustdrive_api");
    sqlx::query(sqlx::AssertSqlSafe(create))
        .execute(owner.pool())
        .await
        .unwrap();
    let member = CatalogDb::connect_lazy(&DbSettings {
        url: url_as(&db.url, &login, "catalog-test"),
        max_connections: 4,
    })
    .unwrap();

    member.check().await.unwrap();
    let directory = PgTenantDirectory::new(&member, Arc::new(ScriptedIds::default()));
    directory
        .register_shard(&Shard::open(shard_id("s0")))
        .await
        .unwrap();
    let placed = directory
        .provision(&OrgId::new("acme"), &PlacementPolicy::LeastTenants)
        .await
        .unwrap();
    assert_eq!(
        directory.placement(placed.tenant).await.unwrap(),
        Some(placed.clone())
    );
    let slug = rustdrive_domain::shard::RoutingKeyKind::SiteSlug;
    directory
        .reserve_route(slug, "docs", placed.tenant)
        .await
        .unwrap();
    assert_eq!(
        directory.route(slug, "docs").await.unwrap(),
        Some(placed.tenant)
    );
    let rewrite = sqlx::query("DELETE FROM _sqlx_migrations")
        .execute(member.pool())
        .await
        .unwrap_err();
    let sqlx::Error::Database(denied) = rewrite else {
        panic!("{rewrite}")
    };
    assert_eq!(denied.code().as_deref(), Some("42501"));

    member.pool().close().await;
    owner.pool().close().await;
    db.drop_db().await;
    let mut admin = sqlx::PgConnection::connect(&db.admin_url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP ROLE {login}")))
        .execute(&mut admin)
        .await
        .unwrap();
}

fn placement(n: u128, org: &str, short_id: &str, shard: &str) -> Placement {
    Placement {
        tenant: rustdrive_domain::TenantId::from_uuid(uuid::Uuid::from_u128(n)),
        org: OrgId::new(org),
        short_id: short_id.to_owned(),
        shard: shard_id(shard),
        epoch: PlacementEpoch::FIRST,
        state: PlacementState::Active,
    }
}

fn unique_violation_on(err: &sqlx::Error) -> Option<String> {
    let sqlx::Error::Database(db) = err else {
        return None;
    };
    (db.code().as_deref() == Some("23505")).then(|| db.constraint().unwrap_or_default().to_owned())
}

/// Task 2.3: the catalog, not each shard, decides `short_id` and `org_id` uniqueness, so two
/// shards can never issue the same object-key prefix or tenant an organization twice.
#[tokio::test]
async fn a_short_id_or_org_on_two_shards_is_a_unique_violation() {
    let Some((db, catalog)) = migrated_catalog().await else {
        return;
    };
    let directory = PgTenantDirectory::new(&catalog, Arc::new(ScriptedIds::default()));
    for id in ["s0", "s1"] {
        directory
            .register_shard(&Shard::open(shard_id(id)))
            .await
            .unwrap();
    }
    upsert_placement(&catalog, &placement(1, "org-a", "aaaaaaaaaaaa", "s0"))
        .await
        .unwrap();

    let same_prefix = placement(2, "org-b", "aaaaaaaaaaaa", "s1");
    let err = upsert_placement(&catalog, &same_prefix).await.unwrap_err();
    assert_eq!(
        unique_violation_on(&err).as_deref(),
        Some("tenant_placements_short_id_key")
    );
    let same_org = placement(3, "org-a", "bbbbbbbbbbbb", "s1");
    let err = upsert_placement(&catalog, &same_org).await.unwrap_err();
    assert_eq!(
        unique_violation_on(&err).as_deref(),
        Some("tenant_placements_org_id_key")
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tenant_placements")
        .fetch_one(catalog.pool())
        .await
        .unwrap();
    assert_eq!(count, 1);

    catalog.pool().close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn the_catalog_refuses_malformed_rows() {
    let Some((db, catalog)) = migrated_catalog().await else {
        return;
    };
    let bad_shard = sqlx::query("INSERT INTO shards (id) VALUES ('S_1')")
        .execute(catalog.pool())
        .await;
    assert!(bad_shard.is_err());
    sqlx::query("INSERT INTO shards (id) VALUES ('s0')")
        .execute(catalog.pool())
        .await
        .unwrap();
    upsert_placement(&catalog, &placement(1, "org-a", "aaaaaaaaaaaa", "s0"))
        .await
        .unwrap();
    // A token hash that is not lower-case hex, and a route for an unknown tenant.
    let bad_hash = sqlx::query(
        "INSERT INTO routing_keys (kind, key, tenant_id)
         VALUES ('share_link', 'NOT-HEX', '00000000-0000-0000-0000-000000000001')",
    )
    .execute(catalog.pool())
    .await;
    assert!(bad_hash.is_err());
    let directory = PgTenantDirectory::new(&catalog, Arc::new(ScriptedIds::default()));
    let unknown = rustdrive_domain::TenantId::from_uuid(uuid::Uuid::from_u128(99));
    let err = directory
        .reserve_route(
            rustdrive_domain::shard::RoutingKeyKind::SiteSlug,
            "docs",
            unknown,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::InvalidRequest);

    catalog.pool().close().await;
    db.drop_db().await;
}

/// Two nodes: each has its own catalog pool, directory and cache. A placement changed through
/// node B's pool drops node A's cached entry within 2 s, long before the 30 s TTL.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_placement_change_on_another_node_drops_the_cached_entry_within_two_seconds() {
    let Some((db, catalog_a)) = migrated_catalog().await else {
        return;
    };
    let catalog_b = db.catalog();
    let node_a = PgTenantDirectory::new(&catalog_a, Arc::new(ScriptedIds::default()));
    let node_b = PgTenantDirectory::new(&catalog_b, Arc::new(ScriptedIds::default()));
    for id in ["s0", "s1"] {
        node_b
            .register_shard(&Shard::open(shard_id(id)))
            .await
            .unwrap();
    }
    let cache_a = DirectoryCache::new(Arc::new(node_a));
    let follower = cache_a.follow().await.unwrap();
    let placed = node_b
        .provision(&OrgId::new("acme"), &PlacementPolicy::Shard(shard_id("s0")))
        .await
        .unwrap();
    assert_eq!(
        cache_a.placement(placed.tenant).await.unwrap(),
        Some(placed.clone())
    );

    let moved = Placement {
        shard: shard_id("s1"),
        epoch: placed.epoch.next(),
        state: PlacementState::Active,
        ..placed.clone()
    };
    let changed_at = Instant::now();
    upsert_placement(&catalog_b, &moved).await.unwrap();
    loop {
        let seen = cache_a.placement(placed.tenant).await.unwrap().unwrap();
        if seen == moved {
            break;
        }
        assert!(
            changed_at.elapsed() < Duration::from_secs(2),
            "node A still routes to {} after 2 s",
            seen.shard
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    follower.abort();
    catalog_a.pool().close().await;
    catalog_b.pool().close().await;
    db.drop_db().await;
}

#[tokio::test]
async fn the_cache_serves_a_known_placement_while_the_catalog_is_down() {
    let Some((db, catalog)) = migrated_catalog().await else {
        return;
    };
    let directory = PgTenantDirectory::new(&catalog, Arc::new(ScriptedIds::default()));
    directory
        .register_shard(&Shard::open(shard_id("s0")))
        .await
        .unwrap();
    // A zero TTL: every read asks the catalog first.
    let cache = DirectoryCache::with_ttl(Arc::new(directory), Duration::ZERO);
    let placed = cache
        .provision(&OrgId::new("acme"), &PlacementPolicy::LeastTenants)
        .await
        .unwrap();
    assert_eq!(
        cache.by_org(&placed.org).await.unwrap(),
        Some(placed.clone())
    );

    catalog.pool().close().await;
    assert_eq!(
        cache.placement(placed.tenant).await.unwrap(),
        Some(placed.clone())
    );
    assert_eq!(
        cache.by_org(&placed.org).await.unwrap(),
        Some(placed.clone())
    );
    let never_seen = rustdrive_domain::TenantId::from_uuid(uuid::Uuid::from_u128(7));
    let err = cache.placement(never_seen).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Unavailable);

    db.drop_db().await;
}

async fn listener_backends(catalog: &CatalogDb) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND query ILIKE 'LISTEN%rustdrive_placements%'",
    )
    .fetch_one(catalog.pool())
    .await
    .unwrap()
}

/// A lost listener connection reconnects and asks for a resync, later changes still arrive,
/// and the connection closes once the subscriber is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_listener_reconnects_with_a_resync_and_closes_without_a_subscriber() {
    let Some((db, catalog)) = migrated_catalog().await else {
        return;
    };
    let directory = PgTenantDirectory::new(&catalog, Arc::new(ScriptedIds::default()));
    directory
        .register_shard(&Shard::open(shard_id("s0")))
        .await
        .unwrap();
    let mut changes = directory.subscribe().await.unwrap();
    assert_eq!(listener_backends(&catalog).await, 1);

    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname = current_database() AND query ILIKE 'LISTEN%rustdrive_placements%'",
    )
    .execute(catalog.pool())
    .await
    .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(10), changes.next()).await;
    assert_eq!(next.unwrap(), Some(PlacementChange::Resync));

    let placed = directory
        .provision(&OrgId::new("acme"), &PlacementPolicy::LeastTenants)
        .await
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(2), changes.next()).await;
    assert_eq!(next.unwrap(), Some(PlacementChange::Tenant(placed.tenant)));

    drop(changes);
    let deadline = Instant::now() + Duration::from_secs(5);
    while listener_backends(&catalog).await > 0 {
        assert!(
            Instant::now() < deadline,
            "the listener outlived its subscriber"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    catalog.pool().close().await;
    db.drop_db().await;
}
