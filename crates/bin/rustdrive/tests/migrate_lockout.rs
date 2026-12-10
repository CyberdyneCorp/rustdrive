//! The DDL lockout of online moves (phase 9, decision L9, task 5.1), on an ordinary server
//! (no logical replication: the moves' `move_replication` records and publication are made by
//! hand, as `preparing` leaves them):
//!
//! - `rustdrive migrate` refuses a shard that records an online move and has migrations
//!   pending, naming the move and `--abort-online-moves`, and migrates the other shards; a
//!   shard whose schema is current is not refused (a node's `--migrate-on-start` keeps
//!   starting during a move);
//! - the schema lock: the replicator's `preparing` (its `record`, shared lock) waits for a
//!   running migration, and a migration waits for a move recording itself, then refuses;
//! - `rustdrive migrate --abort-online-moves` aborts the move through the state machine (the
//!   catalog says `aborted`, the destination's import is discarded), tears its replication
//!   down on both shards, then migrates.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped when unset. Each test creates its
//! databases and drops them at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::BTreeMap;
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::Duration;

use rustdrive_application::ErrorCode;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::tenant_moves::{
    MoveId, MoveMode, MoveStep, MoveStore as _, NewMove, StepChange, VerifyMode,
};
use rustdrive_application::ports::tenant_replicator::{
    ReplicatedMove, ReplicationSide, TenantReplicator as _,
};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::{PlacementEpoch, Shard, ShardId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgTenantDirectory};
use rustdrive_postgres::migrate_guard::{self, GuardError, SCHEMA_LOCK};
use rustdrive_postgres::moves::{PgTenantReplicator, ReplicationShard, ReplicatorSettings};
use rustdrive_postgres::{Database, DbSettings};
use sqlx::{Connection, PgConnection};
use support::node::TestDatabase;
use uuid::Uuid;

const BIN: &str = env!("CARGO_BIN_EXE_rustdrive");

/// Undoes migration 1206 (two indexes and replica identities), the newest of the shard's,
/// so the shard has a migration pending that applies again cleanly.
const UNDO_1206: &str = "
    ALTER TABLE access_keys REPLICA IDENTITY DEFAULT;
    ALTER TABLE confirmation_tokens REPLICA IDENTITY DEFAULT;
    DROP INDEX access_keys_by_tenant_key;
    DROP INDEX confirmation_tokens_by_tenant_token;
    DELETE FROM _sqlx_migrations WHERE version = 1206;";

fn admin_url() -> Option<String> {
    let url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok();
    if url.is_none() {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is unset");
    }
    url
}

fn shard(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

/// Two migrated shard databases, the catalog in `s0`'s with both shards registered.
struct Shards {
    // Dropped last: the pools close first.
    _dbs: [TestDatabase; 2],
    urls: [String; 2],
    s0: Database,
    s1: Database,
    catalog: CatalogDb,
}

impl Shards {
    async fn new(admin: &str) -> Self {
        let dbs = [TestDatabase::new(admin), TestDatabase::new(admin)];
        let connect = |url: &str| {
            Database::connect_lazy(&DbSettings {
                url: url.to_owned(),
                max_connections: 4,
            })
            .unwrap()
        };
        let (s0, s1) = (connect(&dbs[0].url), connect(&dbs[1].url));
        s0.migrate().await.unwrap();
        s1.migrate().await.unwrap();
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: dbs[0].url.clone(),
            max_connections: 2,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let directory = PgTenantDirectory::new(&catalog, Arc::new(UuidV7Ids));
        for id in ["s0", "s1"] {
            directory
                .register_shard(&Shard::open(shard(id)))
                .await
                .unwrap();
        }
        Self {
            urls: [dbs[0].url.clone(), dbs[1].url.clone()],
            _dbs: dbs,
            s0,
            s1,
            catalog,
        }
    }

    fn db(&self, id: &str) -> &Database {
        if id == "s0" { &self.s0 } else { &self.s1 }
    }

    async fn exec(&self, id: &str, sql: &str) {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(self.db(id).pool())
            .await
            .unwrap();
    }

    async fn scalar(&self, id: &str, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.db(id).pool())
            .await
            .unwrap()
    }

    /// `rustdrive migrate` with `args` over both shards.
    fn migrate(&self, args: &[&str]) -> Output {
        Command::new(BIN)
            .arg("migrate")
            .args(args)
            .env_clear()
            .env("RUSTDRIVE_DATABASE__SHARDS__S0__URL", &self.urls[0])
            .env("RUSTDRIVE_DATABASE__SHARDS__S1__URL", &self.urls[1])
            .output()
            .expect("run rustdrive")
    }

    /// Records `shard`'s `role` of move `id` of `tenant`, as `preparing` does.
    async fn record(&self, id: &str, m: MoveId, tenant: TenantId, role: &str) {
        let sql = format!(
            "INSERT INTO move_replication (move_id, tenant_id, role) VALUES ('{}', '{}', '{role}')",
            m.0,
            tenant.as_uuid()
        );
        self.exec(id, &sql).await;
    }

    async fn pending_1206(&self, id: &str) -> bool {
        self.scalar(
            id,
            "SELECT count(*) FROM _sqlx_migrations WHERE version = 1206",
        )
        .await
            == 0
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shard_in_an_online_move_with_migrations_pending_is_refused_naming_the_move() {
    let Some(admin) = admin_url() else { return };
    let shards = Shards::new(&admin).await;
    let (m, tenant) = (MoveId(Uuid::now_v7()), TenantId::from_uuid(Uuid::now_v7()));
    shards.record("s0", m, tenant, "source").await;
    shards.record("s1", m, tenant, "destination").await;
    shards.exec("s1", UNDO_1206).await;

    let out = shards.migrate(&[]);
    let text = stdout(&out);
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("shard s0: schema is current; nothing applied"),
        "a current shard is not refused: {text}"
    );
    let refusal = format!("shard s1: failed: the shard takes part in online moves (move {m}");
    assert!(text.contains(&refusal), "{text}");
    assert!(
        text.contains(&format!("tenant {tenant}, destination")),
        "{text}"
    );
    assert!(text.contains("--abort-online-moves"), "{text}");
    assert!(shards.pending_1206("s1").await, "nothing applied on s1");

    // Torn down: the same command migrates.
    shards.exec("s1", "DELETE FROM move_replication").await;
    let out = shards.migrate(&[]);
    assert!(out.status.success(), "{}", stdout(&out));
    assert!(stdout(&out).contains("shard s1: applied [1206]"));
}

/// Waits until a session holds the schema lock exclusively.
async fn wait_for_schema_lock(db: &Database) {
    for _ in 0..200 {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory'
                AND classid = $1::oid AND objid = $2::oid AND objsubid = 2
                AND mode = 'ExclusiveLock' AND granted)",
        )
        .bind(i64::from(SCHEMA_LOCK.0))
        .bind(i64::from(SCHEMA_LOCK.1))
        .fetch_one(db.pool())
        .await
        .unwrap();
        if held {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the migration never took the schema lock");
}

/// Waits until a session waits for the schema lock shared (a move's `record`).
async fn wait_for_shared_waiter(db: &Database) {
    for _ in 0..200 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory'
                AND classid = $1::oid AND objid = $2::oid AND objsubid = 2
                AND mode = 'ShareLock' AND NOT granted)",
        )
        .bind(i64::from(SCHEMA_LOCK.0))
        .bind(i64::from(SCHEMA_LOCK.1))
        .fetch_one(db.pool())
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("preparing never waited for the schema lock");
}

/// The replicator's `start` (a move's `preparing`) on `s0` → `s1`. Its subscription points
/// at a closed port, so `start` fails at `CREATE SUBSCRIPTION`, after recording the move on
/// both shards: no subscription is ever made on this ordinary server.
fn replicator(shards: &Shards) -> PgTenantReplicator {
    let unreachable = "postgres://rustdrive_replication@127.0.0.1:1/none?sslmode=disable";
    let mut by_shard = BTreeMap::new();
    for (i, id) in ["s0", "s1"].into_iter().enumerate() {
        let replication = (i == 0).then(|| unreachable.to_owned());
        let shard_conn = ReplicationShard::connect_lazy(&shards.urls[i], replication).unwrap();
        by_shard.insert(shard(id), shard_conn);
    }
    let settings = ReplicatorSettings {
        allow_insecure_transport: true,
        failover: false,
    };
    PgTenantReplicator::new(by_shard, settings)
}

/// A migration holding the schema lock (blocked reading `_sqlx_migrations`) makes the real
/// `preparing` wait in `record`, on the lock it takes shared: the move records itself only
/// once the migration is done.
#[tokio::test(flavor = "multi_thread")]
async fn preparing_waits_for_a_running_migration() {
    let Some(admin) = admin_url() else { return };
    let shards = Shards::new(&admin).await;
    shards.exec("s1", UNDO_1206).await;

    let mut blocker = PgConnection::connect(&shards.urls[1]).await.unwrap();
    let mut held = blocker.begin().await.unwrap();
    sqlx::query("LOCK TABLE _sqlx_migrations IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();
    let db = shards.s1.clone();
    let migration = tokio::spawn(async move { migrate_guard::migrate_shard(&db).await });
    wait_for_schema_lock(&shards.s1).await;

    let replicator = Arc::new(replicator(&shards));
    let m = ReplicatedMove {
        id: MoveId(Uuid::now_v7()),
        tenant: TenantId::from_uuid(Uuid::now_v7()),
        from: shard("s0"),
        to: shard("s1"),
    };
    let preparing = tokio::spawn({
        let (replicator, m) = (replicator.clone(), m.clone());
        async move { replicator.start(&m).await }
    });
    wait_for_shared_waiter(&shards.s1).await;
    let records = "SELECT count(*) FROM move_replication";
    assert!(!preparing.is_finished(), "preparing waits");
    assert_eq!(shards.scalar("s1", records).await, 0);

    held.commit().await.unwrap();
    assert_eq!(migration.await.unwrap().unwrap(), [1206]);
    // The subscription cannot reach its closed port: 503 once both shards record the move.
    let err = preparing.await.unwrap().unwrap_err();
    assert!(err.is(ErrorCode::ShardUnavailable), "{err}");
    assert_eq!(
        shards.scalar("s1", records).await,
        1,
        "recorded once migrated"
    );
    assert_eq!(shards.scalar("s0", records).await, 1);
    replicator
        .teardown(&m.from, ReplicationSide::Source, m.id)
        .await
        .unwrap();
    replicator
        .teardown(&m.to, ReplicationSide::Destination, m.id)
        .await
        .unwrap();
}

/// A move recording itself (the shared lock, as `record` takes it): the migration waits for
/// its commit, then sees the record and refuses.
#[tokio::test(flavor = "multi_thread")]
async fn a_migration_waits_for_a_move_recording_itself() {
    let Some(admin) = admin_url() else { return };
    let shards = Shards::new(&admin).await;
    shards.exec("s0", UNDO_1206).await;
    let mut preparing = PgConnection::connect(&shards.urls[0]).await.unwrap();
    let m = MoveId(Uuid::now_v7());
    let mut tx = preparing.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1, $2)")
        .bind(SCHEMA_LOCK.0)
        .bind(SCHEMA_LOCK.1)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO move_replication (move_id, tenant_id, role) VALUES ($1, $1, 'source')",
    )
    .bind(m.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    let db = shards.s0.clone();
    let migration = tokio::spawn(async move { migrate_guard::migrate_shard(&db).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !migration.is_finished(),
        "the migration waits for the record"
    );
    tx.commit().await.unwrap();
    match migration.await.unwrap() {
        Err(GuardError::OnlineMoves(moves)) => {
            assert_eq!(moves.iter().map(|r| r.move_id).collect::<Vec<_>>(), [m.0]);
        }
        other => panic!("not refused: {other:?}"),
    }
    assert!(shards.pending_1206("s0").await);
}

/// A tenant on `s0` moving online to `s1`, at `syncing`: residency and placement as
/// `preparing` leaves them, the records on both shards and the source's publication.
async fn syncing_move(shards: &Shards) -> (MoveId, TenantId) {
    let tenant = TenantId::from_uuid(Uuid::now_v7());
    let t = tenant.as_uuid();
    shards
        .exec(
            "s0",
            &format!(
                "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                     convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped)
                 VALUES ('{t}', 'org-lockout', 'Org', 'lockout', 'k', '\\x00', '\\x00', '\\x00');
                 UPDATE tenant_residency SET claims_paused_at = now() WHERE tenant_id = '{t}';
                 INSERT INTO rustdrive_catalog.tenant_placements (tenant_id, org_id, short_id, shard_id, state)
                 VALUES ('{t}', 'org-lockout', 'lockout', 's0', 'active');"
            ),
        )
        .await;
    shards
        .exec(
            "s1",
            &format!(
                "INSERT INTO tenant_residency (tenant_id, state, epoch) VALUES ('{t}', 'importing', 2)"
            ),
        )
        .await;
    let store = PgMoveStore::new(&shards.catalog);
    let new = NewMove {
        id: MoveId(Uuid::now_v7()),
        tenant,
        from: shard("s0"),
        to: shard("s1"),
        from_epoch: PlacementEpoch::FIRST,
        mode: MoveMode::Online,
        verify_mode: VerifyMode::Incremental,
        force: false,
        estimate_seconds: 0,
        started_by: "test".into(),
    };
    let m = store.create(&new).await.unwrap().id;
    store
        .claim(Some(m), "n", Duration::from_secs(60))
        .await
        .unwrap()
        .unwrap();
    let mut step = MoveStep::Planned;
    for next in [MoveStep::Preparing, MoveStep::Syncing] {
        store
            .advance(m, "n", step, &StepChange::to(next))
            .await
            .unwrap()
            .unwrap();
        step = next;
    }
    store.release(m, "n").await.unwrap();
    shards.record("s0", m, tenant, "source").await;
    shards.record("s1", m, tenant, "destination").await;
    let publication = format!("rd_move_{}", m.0.simple());
    shards
        .exec("s0", &format!("CREATE PUBLICATION {publication}"))
        .await;
    (m, tenant)
}

#[tokio::test(flavor = "multi_thread")]
async fn abort_online_moves_aborts_tears_down_then_migrates() {
    let Some(admin) = admin_url() else { return };
    let shards = Shards::new(&admin).await;
    let (m, tenant) = syncing_move(&shards).await;
    shards.exec("s1", UNDO_1206).await;

    let out = shards.migrate(&["--abort-online-moves"]);
    let text = stdout(&out);
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        text.contains(&format!("shard s0: aborted online move {m}")),
        "{text}"
    );
    assert!(text.contains("shard s1: applied [1206]"), "{text}");

    let store = PgMoveStore::new(&shards.catalog);
    let aborted = store.get(m).await.unwrap().unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted);
    assert!(aborted.error.unwrap().contains("rustdrive migrate"));
    for id in ["s0", "s1"] {
        let records = shards
            .scalar(id, "SELECT count(*) FROM move_replication")
            .await;
        assert_eq!(records, 0, "{id}: torn down");
    }
    let publications = shards
        .scalar(
            "s0",
            "SELECT count(*) FROM pg_publication WHERE pubname LIKE 'rd_move_%'",
        )
        .await;
    assert_eq!(publications, 0);
    let t = tenant.as_uuid();
    let paused = shards
        .scalar(
            "s0",
            &format!(
                "SELECT count(*) FROM tenant_residency
                 WHERE tenant_id = '{t}' AND state = 'active' AND claims_paused_at IS NULL"
            ),
        )
        .await;
    assert_eq!(
        paused, 1,
        "the source serves the tenant with its claims resumed"
    );
    let discarded = shards
        .scalar(
            "s1",
            &format!("SELECT count(*) FROM tenant_residency WHERE tenant_id = '{t}' AND state = 'departed'"),
        )
        .await;
    assert_eq!(discarded, 1, "the destination's import is discarded");
}

/// A move past cut-over cannot abort: the shard stays refused and nothing is migrated.
#[tokio::test(flavor = "multi_thread")]
async fn abort_online_moves_refuses_a_move_past_cut_over() {
    let Some(admin) = admin_url() else { return };
    let shards = Shards::new(&admin).await;
    let (m, _) = syncing_move(&shards).await;
    shards
        .exec(
            "s0",
            &format!(
                "UPDATE rustdrive_catalog.tenant_moves SET step = 'post_verifying' WHERE id = '{}'",
                m.0
            ),
        )
        .await;
    shards.exec("s1", UNDO_1206).await;

    let out = shards.migrate(&["--abort-online-moves"]);
    let text = stdout(&out);
    assert!(!out.status.success(), "{text}");
    assert!(text.contains(&format!("online move {m}")), "{text}");
    assert!(text.contains("post_verifying"), "{text}");
    assert!(shards.pending_1206("s1").await, "nothing migrated");
}
