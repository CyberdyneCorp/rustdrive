//! The sweep's third stack (phase 8, task 3.4): two shards behind the tenant router, tenant A
//! on `s0` and tenant B on `s1`, with the catalog in a database of its own.
//!
//! Each shard is a fresh, migrated database with the real repositories, authorization, audit
//! log and search (the PostgreSQL stack's services), its identity claimed, and an event bus
//! whose `LISTEN` connection is open before the sweep, as on a served node. Blobs and the KMS
//! are the shared fakes (RustFS and the KMS are not sharded, T19). Callers sign in on their
//! tenant's shard; the catalog places A on `s0` and B on `s1`, and the router finds them
//! through the placement cache. Workers are off: nothing runs but the requests.
//!
//! Tenant A also gets a row in every table a tenant move copies (`every_kind.sql`, the move
//! tests' seed), written in SQL before its audit log is chained, so that `copy.rs` copies a
//! sweep-seeded tenant with every kind of row to `s1`. The sweep itself probes only what A's
//! users created through the API (`TenantA`'s IDs and markers), not these rows.
//!
//! [`ShardedStack::misrouted`] builds the same stack with one route deliberately served by a
//! router that sends every tenant to `s0`, as a route that skipped the router would: both the
//! sweep and the routing probe must catch it.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use rustdrive_application::auth::RequestAuthenticator;
use rustdrive_application::fakes::{FakeAuthenticator, FakeBlobStore};
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::tenant_directory::TenantDirectory;
use rustdrive_application::ports::{EventBus, RateLimiter, Wakeups};
use rustdrive_application::tenancy::{DirectoryCache, ShardServices, TenantRouter};
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{RequestContext, Services};
use rustdrive_domain::shard::{Shard, ShardId, short_id_for};
use rustdrive_domain::{Role, TenantId};
use rustdrive_postgres::catalog::{CatalogDb, PgTenantDirectory};
use rustdrive_postgres::{Database, PgEventBus, PgRateLimiter, PgUnitOfWork};
use uuid::Uuid;

use crate::postgres::{DropDatabase, fresh_database, pg_services, settings, sign_in};
use crate::probe::{ShardPools, Watch};
use crate::seed::{chain_audit, dead_job};
use crate::support::{app, serve_app};
use crate::sweep::Outsider;
use crate::{ADMIN_A, ALICE_A, ALICE_B, MALLORY_A, Stack, findings, run_sweep, skip};

/// The route [`ShardedStack::misrouted`] sends to the wrong shard: B's key status, which B's
/// admin must be able to read (the sweep expects a success) and which needs B's own rows.
pub(crate) const MISROUTED: &str = "/v1/admin/keys";

pub(crate) struct ShardedStack {
    s0: ShardDb,
    tenant_a: TenantId,
    base: String,
    // Each shard's database (`s0`'s too) and the catalog's are dropped with their guards
    // (`DROP DATABASE ... WITH (FORCE)`), so the drop order does not matter.
    s1: ShardDb,
    _catalog: DropDatabase,
}

impl ShardedStack {
    /// `None` when `RUSTDRIVE_TEST_DATABASE_URL` is unset.
    pub(crate) async fn new() -> Option<Self> {
        Self::build(None).await
    }

    /// The stack with [`MISROUTED`] served by a router that sends every tenant to `s0`.
    pub(crate) async fn misrouted() -> Option<Self> {
        Self::build(Some(MISROUTED)).await
    }

    async fn build(misroute: Option<&'static str>) -> Option<Self> {
        let (catalog_url, catalog_guard) = fresh_database().await?;
        let blobs = Arc::new(FakeBlobStore::default());
        let ids = ["s0", "s1"].map(|id| ShardId::parse(id).unwrap());
        let catalog = Catalog::open(&catalog_url, [&ids[0], &ids[1]]).await;
        // The rate limits live in the catalog (T3), shared by both shards.
        let limits: Arc<dyn RateLimiter> = Arc::new(PgRateLimiter::on_catalog(&catalog.db));
        let s0 = ShardDb::open("s0", &blobs, &limits).await;
        let s1 = ShardDb::open("s1", &blobs, &limits).await;

        let auth = FakeAuthenticator::default();
        let alice_a = s0.sign_in("org-a", "alice", Role::Member).await;
        let tenant_a = alice_a.tenant;
        auth.insert(ALICE_A, alice_a);
        auth.insert(ADMIN_A, s0.sign_in("org-a", "root", Role::Admin).await);
        auth.insert(
            MALLORY_A,
            s0.sign_in("org-a", "mallory", Role::Member).await,
        );
        let alice_b = s1.sign_in("org-b", "alice", Role::Admin).await;
        assert_ne!(alice_b.tenant, tenant_a);
        catalog.place(tenant_a, "org-a", &s0.id).await;
        catalog.place(alice_b.tenant, "org-b", &s1.id).await;
        auth.insert(ALICE_B, alice_b);

        let auth: Arc<dyn RequestAuthenticator> = Arc::new(auth);
        let tenants = TenantRouter::new([s0.shard(), s1.shard()], catalog.directory);
        let mut served = app(Arc::new(tenants), auth.clone());
        if let Some(path) = misroute {
            let everyone_on_s0 = Arc::new(TenantRouter::with_shard(s0.shard()));
            let wrong = app(everyone_on_s0, auth).into_service::<Body>();
            served = Router::new()
                .route_service(path, wrong)
                .fallback_service(served);
        }
        Some(Self {
            base: serve_app(served).await,
            s0,
            tenant_a,
            s1,
            _catalog: catalog_guard,
        })
    }

    /// Tenant A's ID.
    pub(crate) fn tenant(&self) -> TenantId {
        self.tenant_a
    }

    /// The databases of `s0` (tenant A's) and `s1`, with their URLs.
    pub(crate) fn shards(&self) -> [(&Database, &str); 2] {
        [
            (&self.s0.db, self.s0.url.as_str()),
            (&self.s1.db, self.s1.url.as_str()),
        ]
    }

    /// The routing probe's instrument on `s0`: every connection its pool hands out.
    fn s0_pools(&self) -> ShardPools {
        ShardPools {
            shard: "s0",
            pools: vec![self.s0.acquisitions.clone()],
        }
    }
}

impl Stack for ShardedStack {
    fn base(&self) -> &str {
        &self.base
    }

    fn tenant_a(&self) -> Uuid {
        self.tenant_a.as_uuid()
    }

    async fn seed_admin_data(&self) -> Uuid {
        let job = dead_job(&self.s0.services, self.tenant_a).await;
        every_kind_of_row(&self.s0.db, self.tenant_a).await;
        chain_audit(&self.s0.services).await;
        job
    }

    /// B lives on `s1`, so B's sweep must not touch `s0`. Mallory is a member of A: her calls
    /// belong on `s0`.
    fn probe(&self, who: &Outsider) -> Option<Watch> {
        who.cross_tenant.then(|| self.s0_pools().watch(who.name))
    }
}

/// One shard: a fresh database behind a counted pool, and its services.
struct ShardDb {
    id: ShardId,
    /// The counted pool, as the schema owner, and its URL.
    db: Database,
    url: String,
    services: Services,
    uow: PgUnitOfWork,
    acquisitions: rustdrive_postgres::testing::AcquireCounter,
    // The held `LISTEN` connection, taken before any probe window opens.
    _bus: Arc<PgEventBus>,
    _wakeups: Wakeups,
    _db: DropDatabase,
}

impl ShardDb {
    async fn open(id: &str, blobs: &Arc<FakeBlobStore>, limits: &Arc<dyn RateLimiter>) -> Self {
        let (url, guard) = fresh_database()
            .await
            .expect("RUSTDRIVE_TEST_DATABASE_URL is set");
        let (db, acquisitions) = Database::connect_lazy_counted(&settings(&url)).unwrap();
        db.migrate().await.unwrap();
        let id = ShardId::parse(id).unwrap();
        claim_identity(&db, &id).await;
        let bus = Arc::new(PgEventBus::new(&db));
        let wakeups = bus.subscribe().await.unwrap();
        let uow = PgUnitOfWork::new(&db).with_bus(bus.clone());
        let mut services = pg_services(&db, uow.clone(), blobs.clone());
        services.rate_limiter = limits.clone();
        Self {
            services,
            id,
            db,
            url,
            uow,
            acquisitions,
            _bus: bus,
            _wakeups: wakeups,
            _db: guard,
        }
    }

    /// The shard as the router sees it: each request's transactions bound to its tenant.
    fn shard(&self) -> ShardServices {
        let binding = Arc::new(self.uow.clone());
        ShardServices::new(self.id.clone(), self.services.clone(), binding)
    }

    /// Signs `subject` of `org` in on this shard, provisioning its tenant here.
    async fn sign_in(&self, org: &str, subject: &str, role: Role) -> RequestContext {
        let provisioner = Provisioner::new(&self.services, KmsKeyId("test-master".into()));
        sign_in(&provisioner, org, subject, role).await
    }
}

/// Writes the shard's identity, as `rustdrive admin shard add` does.
async fn claim_identity(db: &Database, id: &ShardId) {
    sqlx::query("SELECT rustdrive_claim_shard_identity($1, $2)")
        .bind(id.as_str())
        .bind(INSTALLATION)
        .execute(db.pool())
        .await
        .unwrap();
}

/// The move tests' rows of every kind (`moves_support/every_kind.sql`), added to `tenant`.
async fn every_kind_of_row(db: &Database, tenant: TenantId) {
    const EVERY_KIND: &str =
        include_str!("../../../adapters/postgres/tests/moves_support/every_kind.sql");
    let sql = EVERY_KIND
        .replace("{tenant}", &tenant.as_uuid().to_string())
        .replace("{events}", "6");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .execute(db.pool())
        .await
        .unwrap();
}

/// The test installation's ID, shared by both shards.
const INSTALLATION: Uuid = Uuid::from_u128(0x8_0001);

/// The catalog: both shards registered, and the placement directory behind its cache.
struct Catalog {
    db: CatalogDb,
    directory: Arc<dyn TenantDirectory>,
}

impl Catalog {
    async fn open(url: &str, shards: [&ShardId; 2]) -> Self {
        let db = CatalogDb::connect_lazy(&settings(url)).unwrap();
        db.migrate().await.unwrap();
        let directory = PgTenantDirectory::new(&db, Arc::new(UuidV7Ids));
        for id in shards {
            directory
                .register_shard(&Shard::open(id.clone()))
                .await
                .unwrap();
        }
        let directory = Arc::new(DirectoryCache::new(Arc::new(directory)));
        Self { db, directory }
    }

    /// Places `tenant`, already provisioned on `shard`, as `rustdrive admin tenant place` and
    /// a completed provisioning leave it.
    async fn place(&self, tenant: TenantId, org: &str, shard: &ShardId) {
        sqlx::query(
            "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, state)
             VALUES ($1, $2, $3, $4, 'active')",
        )
        .bind(tenant.as_uuid())
        .bind(org)
        .bind(short_id_for(tenant))
        .bind(shard.as_str())
        .execute(self.db.pool())
        .await
        .unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_operation_is_isolated_across_shards() {
    let Some(stack) = ShardedStack::new().await else {
        return skip("the two-shard sweep");
    };
    run_sweep(&stack).await;
}

/// The deliberately mis-wired build: B's key status is served from `s0`. The sweep sees B's
/// admin fail to read its own keys there, and the probe sees `s0` hand out connections.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_misrouted_route_fails_the_sweep_and_the_probe() {
    let Some(stack) = ShardedStack::misrouted().await else {
        return skip("the misrouted two-shard sweep");
    };
    let found = findings(&stack).await;
    assert!(
        found
            .violations
            .iter()
            .any(|v| v.starts_with("tenant B admin: keyStatus")),
        "the sweep must flag the misrouted route, found {:#?}",
        found.violations
    );
    assert!(
        found
            .misrouted
            .iter()
            .any(|m| m.starts_with("tenant B admin: ")),
        "the probe must see B's calls on s0, found {:#?}",
        found.misrouted
    );
}
