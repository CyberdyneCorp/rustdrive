//! `moves.replication_janitor` (phase 9, decision L11, task 5.2) on two `wal_level = logical`
//! servers (`scripts/pg_logical_pair.sh up`, then `env`: `RUSTDRIVE_LOGICAL_PUBLISHER_URL`,
//! `RUSTDRIVE_LOGICAL_SUBSCRIBER_URL`, `RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO`; skipped when
//! unset, and `.github/workflows/online-move.yml` requires them): shard `s0` (and the catalog)
//! on the publisher, `s1` on the subscriber, and `PgTenantReplicator` starting moves between
//! them as `preparing` does, then stopping (a killed mover):
//!
//! - the objects of a move the catalog says aborted (publication, subscription, main slot, a
//!   table-sync slot left by hand so one always exists, records) are all dropped by the
//!   janitors of both shards;
//! - a running move's objects stay;
//! - the objects of a move the catalog does not know (restored from an older backup) stay
//!   for an hour from the shard's record, then go.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rustdrive_application::fakes::{FakeClock, FakeSingletonLock};
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_moves::{
    MoveId, MoveMode, MoveStep, MoveStore, NewMove, StepChange, VerifyMode,
};
use rustdrive_application::ports::tenant_replicator::{
    ObjectKind, ReplicatedMove, ReplicationSide, TenantReplicator,
};
use rustdrive_application::tenancy::replication_janitor::ReplicationJanitor;
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, Shard, ShardId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgTenantDirectory};
use rustdrive_postgres::moves::{PgTenantReplicator, ReplicationShard, ReplicatorSettings};
use rustdrive_postgres::{Database, DbSettings};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use uuid::Uuid;

const PUBLISHER_URL: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_URL";
const SUBSCRIBER_URL: &str = "RUSTDRIVE_LOGICAL_SUBSCRIBER_URL";
const PUBLISHER_CONNINFO: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO";
/// The replication role of L12, created on the publisher server.
const ROLE: &str = "rustdrive_replication";

/// The tests share the two servers and their replication role: one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn s(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

async fn exec(url: &str, sql: &str) {
    let mut conn = PgConnection::connect(url).await.unwrap();
    if let Err(err) = sqlx::raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&mut conn)
        .await
    {
        panic!("{sql}: {err}");
    }
}

/// A unique database name.
fn unique() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "rj_{}_{}_{}",
        std::process::id(),
        nanos % 1_000_000_000,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A migrated shard database on the server `admin` reaches.
struct ShardDb {
    admin: String,
    name: String,
    url: String,
    db: Database,
}

impl ShardDb {
    async fn new(admin: &str) -> Self {
        let name = unique();
        exec(admin, &format!("CREATE DATABASE {name}")).await;
        let (base, _) = admin.rsplit_once('/').unwrap();
        let url = format!("{base}/{name}");
        let db = Database::connect_lazy(&DbSettings {
            url: url.clone(),
            max_connections: 4,
        })
        .unwrap();
        db.migrate().await.unwrap();
        Self {
            admin: admin.to_owned(),
            name,
            url,
            db,
        }
    }

    /// Drops the database with its subscriptions (detached first) and its slots.
    async fn remove(&self) {
        self.db.pool().close().await;
        if let Ok(mut conn) = PgConnection::connect(&self.url).await {
            let subs: Vec<String> = sqlx::query_scalar(
                "SELECT subname::text FROM pg_subscription
                 WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = current_database())",
            )
            .fetch_all(&mut conn)
            .await
            .unwrap_or_default();
            for sub in subs {
                for sql in [
                    format!("ALTER SUBSCRIPTION {sub} DISABLE"),
                    format!("ALTER SUBSCRIPTION {sub} SET (slot_name = NONE)"),
                    format!("DROP SUBSCRIPTION {sub}"),
                ] {
                    let _ = sqlx::raw_sql(AssertSqlSafe(sql)).execute(&mut conn).await;
                }
            }
        }
        let mut conn = PgConnection::connect(&self.admin).await.unwrap();
        for _ in 0..20 {
            let left: i64 = sqlx::query_scalar(
                "SELECT count(CASE WHEN active THEN pg_terminate_backend(active_pid)
                                   ELSE pg_drop_replication_slot(slot_name) IS NULL END)
                 FROM pg_replication_slots WHERE database = $1",
            )
            .bind(&self.name)
            .fetch_one(&mut conn)
            .await
            .unwrap_or(1);
            if left == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name);
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
    }
}

/// `s0` on the publisher with the catalog, `s1` on the subscriber, and the replicator.
struct World {
    s0: ShardDb,
    s1: ShardDb,
    catalog: CatalogDb,
    replicator: Arc<PgTenantReplicator>,
    clock: Arc<FakeClock>,
}

impl World {
    async fn new() -> Option<Self> {
        let (Some(publisher), Some(subscriber), Some(conninfo)) = (
            var(PUBLISHER_URL),
            var(SUBSCRIBER_URL),
            var(PUBLISHER_CONNINFO),
        ) else {
            eprintln!(
                "skipping: {PUBLISHER_URL}, {SUBSCRIBER_URL} and {PUBLISHER_CONNINFO} are not set"
            );
            return None;
        };
        let field = |key: &str| {
            conninfo
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        let (host, port) = (field("host")?, field("port").unwrap_or("5432".into()));
        let (s0, s1) = (
            ShardDb::new(&publisher).await,
            ShardDb::new(&subscriber).await,
        );
        exec(
            &publisher,
            &format!(
                "DO $$ BEGIN
                     IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{ROLE}') THEN
                         CREATE ROLE {ROLE} LOGIN REPLICATION PASSWORD '{ROLE}';
                     END IF;
                 END $$;
                 ALTER ROLE {ROLE} LOGIN REPLICATION NOSUPERUSER PASSWORD '{ROLE}'"
            ),
        )
        .await;
        exec(&s0.url, "SELECT rustdrive_grant_replication()").await;
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: s0.url.clone(),
            max_connections: 2,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let directory = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids));
        for id in ["s0", "s1"] {
            directory.register_shard(&Shard::open(s(id))).await.unwrap();
        }
        let replication_url = format!(
            "postgres://{ROLE}:{ROLE}@{host}:{port}/{}?sslmode=disable",
            s0.name
        );
        let shards = BTreeMap::from([
            (
                s("s0"),
                ReplicationShard::connect_lazy(&s0.url, Some(replication_url)).unwrap(),
            ),
            (
                s("s1"),
                ReplicationShard::connect_lazy(&s1.url, None).unwrap(),
            ),
        ]);
        let settings = ReplicatorSettings {
            allow_insecure_transport: true,
            failover: false,
        };
        let clock = Arc::new(FakeClock::default());
        clock.set(time::OffsetDateTime::now_utc());
        Some(Self {
            s0,
            s1,
            catalog,
            replicator: Arc::new(PgTenantReplicator::new(shards, settings)),
            clock,
        })
    }

    async fn remove(self) {
        self.catalog.pool().close().await;
        self.s1.remove().await;
        self.s0.remove().await;
    }

    /// A tenant on `s0` with a placement, and its replication started to `s1`; recorded in
    /// the catalog at `step` unless `None` (a move the catalog does not know).
    async fn started(&self, n: u8, step: Option<MoveStep>) -> ReplicatedMove {
        let tenant = TenantId::from_uuid(Uuid::now_v7());
        let t = tenant.as_uuid();
        exec(
            &self.s0.url,
            &format!(
                "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                     convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
                 VALUES ('{t}', 'org-{n}', 'Org', 'rj{n}', 'k', '\\x00', '\\x00', '\\x00');
                 INSERT INTO rustdrive_catalog.tenant_placements
                     (tenant_id, org_id, short_id, shard_id, state)
                 VALUES ('{t}', 'org-{n}', 'rj{n}', 's0', 'active');"
            ),
        )
        .await;
        let id = match step {
            Some(step) => self.catalog_move(tenant, step).await,
            None => MoveId(Uuid::now_v7()),
        };
        let m = ReplicatedMove {
            id,
            tenant,
            from: s("s0"),
            to: s("s1"),
        };
        self.replicator.start(&m).await.unwrap();
        m
    }

    async fn catalog_move(&self, tenant: TenantId, step: MoveStep) -> MoveId {
        let store = PgMoveStore::new(&self.catalog);
        let new = NewMove {
            id: MoveId(Uuid::now_v7()),
            tenant,
            from: s("s0"),
            to: s("s1"),
            from_epoch: PlacementEpoch::FIRST,
            mode: MoveMode::Online,
            verify_mode: VerifyMode::Incremental,
            force: false,
            estimate_seconds: 0,
            started_by: "test".into(),
        };
        let id = store.create(&new).await.unwrap().id;
        store
            .claim(Some(id), "n", Duration::from_secs(60))
            .await
            .unwrap();
        store
            .advance(
                id,
                "n",
                MoveStep::Planned,
                &StepChange::to(MoveStep::Preparing),
            )
            .await
            .unwrap()
            .unwrap();
        let next = if step == MoveStep::Aborted {
            store.request_abort(id, "killed", None).await.unwrap();
            MoveStep::Aborted
        } else {
            step
        };
        store
            .advance(id, "n", MoveStep::Preparing, &StepChange::to(next))
            .await
            .unwrap()
            .unwrap();
        store.release(id, "n").await.unwrap();
        id
    }

    fn janitor(&self, shard: &str) -> ReplicationJanitor {
        ReplicationJanitor::new(
            self.replicator.clone(),
            Arc::new(PgMoveStore::new(&self.catalog)) as Arc<dyn MoveStore>,
            self.clock.clone(),
            s(shard),
        )
    }

    /// One tick of each shard's janitor, the destination's first (as the mover tears down).
    async fn tick(&self) {
        let lock = FakeSingletonLock::default();
        for shard in ["s1", "s0"] {
            let janitor = self.janitor(shard);
            let mut guard = lock.try_acquire(janitor.name()).await.unwrap().unwrap();
            janitor.tick(guard.as_mut()).await.unwrap();
        }
    }

    /// The objects (records included) of `m` on both shards, by kind.
    async fn objects(&self, m: &ReplicatedMove) -> BTreeMap<ObjectKind, usize> {
        let mut kinds = BTreeMap::new();
        for shard in ["s0", "s1"] {
            for object in self.replicator.list_objects(&s(shard)).await.unwrap() {
                if object.move_id == Some(m.id) {
                    *kinds.entry(object.kind).or_default() += 1;
                }
            }
        }
        kinds
    }

    /// Leaves a table-sync slot of `m` on the source, as a sync worker killed mid-copy does:
    /// named after the subscription OID the source records (`pg_<suboid>_sync_<relid>_<sysid>`,
    /// relid 0 so it never collides with a real worker's). Returns its name.
    async fn leave_sync_slot(&self, m: &ReplicatedMove) -> String {
        let mut conn = PgConnection::connect(&self.s0.url).await.unwrap();
        let oid: sqlx::postgres::types::Oid =
            sqlx::query_scalar("SELECT subscription_oid FROM move_replication WHERE move_id = $1")
                .bind(m.id.0)
                .fetch_one(&mut conn)
                .await
                .unwrap();
        let sysid: i64 = sqlx::query_scalar("SELECT system_identifier FROM pg_control_system()")
            .fetch_one(self.s1.db.pool())
            .await
            .unwrap();
        let name = format!("pg_{}_sync_0_{sysid}", oid.0);
        sqlx::query("SELECT pg_create_logical_replication_slot($1, 'pgoutput')")
            .bind(&name)
            .execute(&mut conn)
            .await
            .unwrap();
        name
    }

    /// The slot names on `s0`'s database.
    async fn slots(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT slot_name::text FROM pg_replication_slots WHERE database = current_database()",
        )
        .fetch_all(self.s0.db.pool())
        .await
        .unwrap()
    }

    async fn teardown(&self, m: &ReplicatedMove) {
        self.replicator
            .teardown(&s("s1"), ReplicationSide::Destination, m.id)
            .await
            .unwrap();
        self.replicator
            .teardown(&s("s0"), ReplicationSide::Source, m.id)
            .await
            .unwrap();
    }
}

/// Publication, subscription, main slot, and a record on each shard; table-sync slots too
/// while the tables are syncing.
fn assert_started(kinds: &BTreeMap<ObjectKind, usize>) {
    assert_eq!(kinds.get(&ObjectKind::Publication), Some(&1), "{kinds:?}");
    assert_eq!(kinds.get(&ObjectKind::Subscription), Some(&1), "{kinds:?}");
    assert!(kinds.get(&ObjectKind::Slot) >= Some(&1), "{kinds:?}");
    assert_eq!(kinds.get(&ObjectKind::Record), Some(&2), "{kinds:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_janitor_drops_an_aborted_moves_objects_and_keeps_a_running_ones() {
    let _serial = SERIAL.lock().await;
    let Some(world) = World::new().await else {
        return;
    };
    let aborted = world.started(1, Some(MoveStep::Aborted)).await;
    let running = world.started(2, Some(MoveStep::Syncing)).await;
    let sync_slot = world.leave_sync_slot(&aborted).await;
    assert_started(&world.objects(&aborted).await);
    assert_started(&world.objects(&running).await);
    assert!(world.slots().await.contains(&sync_slot), "{sync_slot}");

    world.tick().await;
    assert_eq!(
        world.objects(&aborted).await,
        BTreeMap::new(),
        "all dropped"
    );
    assert!(!world.slots().await.contains(&sync_slot), "{sync_slot}");
    assert_started(&world.objects(&running).await);

    world.teardown(&running).await;
    world.remove().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_move_unknown_to_the_catalog_is_dropped_an_hour_after_it_was_recorded() {
    let _serial = SERIAL.lock().await;
    let Some(world) = World::new().await else {
        return;
    };
    let unknown = world.started(3, None).await;
    world.tick().await;
    assert_started(&world.objects(&unknown).await);

    world.clock.advance(Duration::from_mins(61));
    world.tick().await;
    assert_eq!(
        world.objects(&unknown).await,
        BTreeMap::new(),
        "all dropped"
    );
    world.remove().await;
}
