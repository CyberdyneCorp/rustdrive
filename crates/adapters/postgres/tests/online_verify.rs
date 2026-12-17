//! `PgMoveVerifier` and the three verification passes of an online move (phase 9, W2-VERIFY,
//! tasks 4.1–4.3, decision L15) on migrated shard databases.
//!
//! On one ordinary server (`RUSTDRIVE_TEST_DATABASE_URL`, a superuser), with the seed of
//! `moves_support/every_kind.sql`:
//! - a chunk spanning a whole table has `rustdrive_move_checksum`'s count and digest, for every
//!   copied table; chunks of one row walk a table in key order, composite keys included, and
//!   their counts add up;
//! - row digests answer the rows that exist, by key, and change with the row;
//! - `not_moved_in` counts the tenant's events above and up to a sequence;
//! - an exported snapshot is read as of its export, until released or its time is up;
//! - a table missing on the shard is an error naming it.
//!
//! On two `wal_level = logical` servers (`scripts/pg_logical_pair.sh up`, then `env`:
//! `RUSTDRIVE_LOGICAL_PUBLISHER_URL`, `RUSTDRIVE_LOGICAL_SUBSCRIBER_URL`,
//! `RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO`), online moves through `TenantMoves` with every
//! PostgreSQL adapter (catalog on the source's database), the tenant writing through the tenant
//! gate (`rustdrive_enter_tenant`) as a routed request does:
//! - an incremental move of a writing tenant walks pass 1 and passes 2 and 3 (`matched`);
//! - a row altered on the destination after the apply wrote it fails pass 2 naming the table;
//! - an event that arrives without `moved_in` (its replica trigger disabled) fails pass 2, also
//!   one numbered below `verified_seq` that commits after pass 1 walked `events`;
//! - a change the destination drops without logging its key passes pass 2 and fails pass 3:
//!   `mismatch` naming the table, the source rows held from the departed purge until released;
//! - `--verify full` runs neither pass 1 nor pass 3.
//!
//! Each test skips when its variables are unset (`online-move.yml` requires them); the logical
//! tests run one at a time and drop the databases they create.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::collections::BTreeMap;
use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;
use rustdrive_application::ErrorCode;
use rustdrive_application::fakes::FakeSingletonLock;
use rustdrive_application::jobs::SingletonTask;
use rustdrive_application::ports::SingletonLock;
use rustdrive_application::ports::clock::SystemClock;
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::move_verifier::{KeyRange, MoveVerifier, key_text};
use rustdrive_application::ports::tenant_mover::TenantMover;
use rustdrive_application::ports::tenant_moves::{MoveId, MoveStep, TenantMove};
use rustdrive_application::tenancy::departed_purge::DepartedPurge;
use rustdrive_application::tenancy::moves::{
    MoveDeps, MoveRequest, MoveSettings, OnlineSettings, Progress, TenantMoves, source_held,
};
use rustdrive_domain::shard::{MoveModeRequest, Shard as ShardInfo, VerifyMode};
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgShardMoveControl, PgTenantDirectory};
use rustdrive_postgres::moves::manifest::MANIFEST;
use rustdrive_postgres::moves::{
    MoverShard, PgMoveVerifier, PgTenantMover, PgTenantReplicator, ReplicationShard,
    ReplicatorSettings,
};
use rustdrive_postgres::{Database, DbSettings};
use serde_json::{Value, json};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use uuid::Uuid;

use moves_support::{chain, seed, set_residency, shard, shard_db, tenant};

const PUBLISHER_URL: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_URL";
const SUBSCRIBER_URL: &str = "RUSTDRIVE_LOGICAL_SUBSCRIBER_URL";
const PUBLISHER_CONNINFO: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO";

/// The replication role of L12, created on the publisher server by these tests.
const ROLE: &str = "rustdrive_replication";

/// How long a move may take before the test fails.
const WAIT: Duration = Duration::from_secs(240);

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// A `skipping` line, which `scripts/run_named_tests.sh` turns into a failure.
fn skip(test: &str, unset: &str) {
    eprintln!("skipping {test}: {unset} not set");
}

fn verifier_over(shards: &[(&str, &Database)]) -> PgMoveVerifier {
    PgMoveVerifier::new(
        shards
            .iter()
            .map(|(id, db)| (shard(id), db.pool().clone()))
            .collect(),
    )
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

/// The copied tables of the manifest.
fn copied_tables() -> impl Iterator<Item = &'static str> {
    MANIFEST.iter().filter(|e| e.copied()).map(|e| e.table)
}

// ---------------------------------------------------------------------------------------------
// One ordinary server.
// ---------------------------------------------------------------------------------------------

/// Task 4.1: whole-table chunks equal the phase-8 checksum; one-row chunks walk every row.
#[tokio::test]
async fn chunks_have_the_phase_8_checksum_and_walk_every_row_in_key_order() {
    let Some(db) = shard_db().await else {
        skip(
            "chunks_have_the_phase_8_checksum_and_walk_every_row_in_key_order",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let (x, y) = (tenant(0x7001), tenant(0x7002));
    seed(&db, x, 3).await;
    seed(&db, y, 1).await;
    let mover = moves_support::mover(&[("s0", &db)], Duration::from_hours(1)).await;
    let verifier = verifier_over(&[("s0", &db)]);
    let s0 = shard("s0");
    let all = KeyRange::default();
    for table in copied_tables() {
        let whole = verifier.chunk(&s0, x, table, &all, None).await.unwrap();
        let checksum = mover.checksum(&s0, x, table).await.unwrap();
        assert_eq!(
            (whole.rows, whole.digest.as_str()),
            (checksum.rows, checksum.digest.as_str()),
            "{table}"
        );
        // One row per chunk, in key order, until a chunk comes back short.
        let (mut after, mut rows, mut keys) = (None, 0, Vec::new());
        loop {
            let range = KeyRange {
                after: after.clone(),
                through: None,
            };
            let chunk = verifier
                .chunk(&s0, x, table, &range, Some(1))
                .await
                .unwrap();
            rows += chunk.rows;
            let Some(last) = chunk.last else { break };
            keys.push(key_text(&last));
            after = Some(last);
        }
        assert_eq!(rows, whole.rows, "{table}");
        assert_eq!(keys.len() as u64, whole.rows, "{table}");
    }
    // A bounded range: the events of x up to the second one.
    let events = |range| verifier.chunk(&s0, x, "events", range, None);
    let first = verifier
        .chunk(&s0, x, "events", &KeyRange::default(), Some(2))
        .await
        .unwrap();
    let through = KeyRange {
        after: None,
        through: first.last.clone(),
    };
    assert_eq!(events(&through).await.unwrap(), first);
    assert!(
        first.last.unwrap()["seq"].is_i64(),
        "keys carry their columns"
    );
}

/// Task 4.2: row digests by key; a changed row has another digest, a missing one none.
#[tokio::test]
async fn row_digests_answer_existing_rows_by_key_and_follow_their_changes() {
    let Some(db) = shard_db().await else {
        skip(
            "row_digests_answer_existing_rows_by_key_and_follow_their_changes",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let x = tenant(0x7003);
    seed(&db, x, 2).await;
    let verifier = verifier_over(&[("s0", &db)]);
    let s0 = shard("s0");
    let all = verifier
        .chunk(&s0, x, "nodes", &KeyRange::default(), Some(1))
        .await
        .unwrap();
    let key = all.last.unwrap();
    let missing = json!({"tenant_id": x.as_uuid(), "id": Uuid::new_v4()});
    let keys = [key.clone(), missing];
    let before = verifier.row_digests(&s0, x, "nodes", &keys).await.unwrap();
    assert_eq!(before.keys().cloned().collect::<Vec<_>>(), [key_text(&key)]);
    let id = key["id"].as_str().unwrap();
    exec(
        &db.url,
        &format!("UPDATE nodes SET name = name || '-changed' WHERE id = '{id}'"),
    )
    .await;
    let after = verifier.row_digests(&s0, x, "nodes", &keys).await.unwrap();
    assert_ne!(before, after);
    assert!(
        verifier
            .row_digests(&s0, x, "nodes", &[])
            .await
            .unwrap()
            .is_empty()
    );
}

/// Task 4.2: events not `moved_in` of the tenant, within the sequence bounds.
#[tokio::test]
async fn not_moved_in_counts_the_tenants_events_within_the_bounds() {
    let Some(db) = shard_db().await else {
        skip(
            "not_moved_in_counts_the_tenants_events_within_the_bounds",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let (x, y) = (tenant(0x7004), tenant(0x7005));
    seed(&db, x, 4).await;
    seed(&db, y, 2).await;
    let verifier = verifier_over(&[("s0", &db)]);
    let s0 = shard("s0");
    let seqs: Vec<i64> =
        sqlx::query_scalar("SELECT seq FROM events WHERE tenant_id = $1 ORDER BY seq")
            .bind(x.as_uuid())
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(seqs.len(), 5);
    let all = verifier.not_moved_in(&s0, x, None, None).await.unwrap();
    assert_eq!(all, 5);
    let above = verifier
        .not_moved_in(&s0, x, Some(seqs[1]), None)
        .await
        .unwrap();
    assert_eq!(above, 3);
    let within = verifier
        .not_moved_in(&s0, x, Some(seqs[0]), Some(seqs[2]))
        .await
        .unwrap();
    assert_eq!(within, 2);
    exec(
        &db.url,
        &format!(
            "ALTER TABLE events DISABLE TRIGGER USER;
             UPDATE events SET moved_in = true WHERE tenant_id = '{}' AND seq > {};
             ALTER TABLE events ENABLE TRIGGER USER",
            x.as_uuid(),
            seqs[2]
        ),
    )
    .await;
    assert_eq!(verifier.not_moved_in(&s0, x, None, None).await.unwrap(), 3);
}

/// Task 4.3: a snapshot reads the shard as of its export, until released or expired.
#[tokio::test]
async fn an_exported_snapshot_reads_the_shard_as_of_its_export_until_released_or_expired() {
    let Some(db) = shard_db().await else {
        skip(
            "an_exported_snapshot_reads_the_shard_as_of_its_export_until_released_or_expired",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let x = tenant(0x7006);
    seed(&db, x, 2).await;
    let mover = moves_support::mover(&[("s0", &db)], Duration::from_hours(1)).await;
    let verifier = verifier_over(&[("s0", &db)]);
    let s0 = shard("s0");
    let id = MoveId(Uuid::new_v4());
    let before = mover.checksum(&s0, x, "nodes").await.unwrap();
    let name = verifier
        .export_snapshot(&s0, id, Duration::from_mins(10))
        .await
        .unwrap();
    assert_ne!(name, "");
    exec(
        &db.url,
        &format!(
            "UPDATE nodes SET name = name || '-later' WHERE tenant_id = '{}'",
            x.as_uuid()
        ),
    )
    .await;
    let now = mover.checksum(&s0, x, "nodes").await.unwrap();
    assert_ne!(now, before);
    let then = verifier
        .snapshot_checksum(&s0, id, x, "nodes")
        .await
        .unwrap();
    assert_eq!(then, Some(before), "as of the export");
    // Not exported on another shard, nor under another move.
    let other = MoveId(Uuid::new_v4());
    assert_eq!(
        verifier
            .snapshot_checksum(&s0, other, x, "nodes")
            .await
            .unwrap(),
        None
    );
    verifier.release_snapshot(id).await;
    assert_eq!(
        verifier
            .snapshot_checksum(&s0, id, x, "nodes")
            .await
            .unwrap(),
        None
    );

    // Held for 200 ms only.
    verifier
        .export_snapshot(&s0, id, Duration::from_millis(200))
        .await
        .unwrap();
    assert!(
        verifier
            .snapshot_checksum(&s0, id, x, "nodes")
            .await
            .unwrap()
            .is_some()
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        verifier
            .snapshot_checksum(&s0, id, x, "nodes")
            .await
            .unwrap(),
        None
    );
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity
         WHERE datname = current_database() AND backend_xid IS NULL AND state = 'idle in transaction'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(open, 0, "the exporting transaction ended");
}

/// Task 4.1: a table missing on the shard is an error naming it; a table no move copies is
/// refused.
#[tokio::test]
async fn a_table_missing_on_the_shard_is_an_error_naming_it() {
    let Some(db) = shard_db().await else {
        skip(
            "a_table_missing_on_the_shard_is_an_error_naming_it",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let x = tenant(0x7007);
    let verifier = verifier_over(&[("s0", &db)]);
    let s0 = shard("s0");
    exec(&db.url, "DROP TABLE comment_mentions").await;
    let err = verifier
        .chunk(&s0, x, "comment_mentions", &KeyRange::default(), Some(10))
        .await
        .unwrap_err();
    let cause = std::error::Error::source(&err)
        .map(ToString::to_string)
        .unwrap_or_default();
    assert!(cause.contains("comment_mentions"), "{err}: {cause}");
    let refused = verifier
        .chunk(&s0, x, "pg_class", &KeyRange::default(), None)
        .await
        .unwrap_err();
    assert!(refused.is(ErrorCode::InvalidRequest), "{refused}");
}

// ---------------------------------------------------------------------------------------------
// Two logical servers: online moves verified end to end.
// ---------------------------------------------------------------------------------------------

/// The logical pair from the environment.
struct Pair {
    publisher: String,
    subscriber: String,
}

impl Pair {
    fn or_skip(test: &str) -> Option<Self> {
        let pair = (|| {
            var(PUBLISHER_CONNINFO)?;
            Some(Self {
                publisher: var(PUBLISHER_URL)?,
                subscriber: var(SUBSCRIBER_URL)?,
            })
        })();
        if pair.is_none() {
            skip(
                test,
                &format!("{PUBLISHER_URL}, {SUBSCRIBER_URL} and {PUBLISHER_CONNINFO} are"),
            );
        }
        pair
    }

    /// A shard database on the publisher (the source) and one on the subscriber.
    async fn shards(&self) -> (PairShard, PairShard) {
        let source = PairShard::new(&self.publisher).await;
        (source, PairShard::new(&self.subscriber).await)
    }

    /// How the subscriber reaches database `db` on the publisher.
    fn replication_url(db: &str) -> String {
        let conninfo = var(PUBLISHER_CONNINFO).unwrap();
        let field = |key: &str| {
            conninfo
                .split_whitespace()
                .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                .map(str::to_owned)
        };
        let host = field("host").unwrap();
        let port = field("port").unwrap_or_else(|| "5432".to_owned());
        format!("postgres://{ROLE}:{ROLE}@{host}:{port}/{db}?sslmode=disable")
    }
}

/// A migrated shard database on the server `admin` reaches.
struct PairShard {
    admin: String,
    name: String,
    url: String,
    db: Database,
}

impl PairShard {
    async fn new(admin: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!(
            "ov_{}_{}_{}",
            std::process::id(),
            nanos % 1_000_000_000,
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        exec(admin, &format!("CREATE DATABASE {name}")).await;
        let (base, _) = admin.rsplit_once('/').unwrap();
        let url = format!("{base}/{name}");
        let db = Database::connect_lazy(&DbSettings {
            url: url.clone(),
            max_connections: 8,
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

    /// Drops the database with its subscriptions (detached first) and the slots it holds.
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

/// Drops both databases of a test.
async fn remove(source: &PairShard, destination: &PairShard) {
    destination.remove().await;
    source.remove().await;
}

/// Runs `body`, then `after` even when `body` panics.
async fn finally<T>(body: impl Future<Output = T>, after: impl Future<Output = ()>) -> T {
    let outcome = AssertUnwindSafe(body).catch_unwind().await;
    after.await;
    outcome.unwrap_or_else(|panic| resume_unwind(panic))
}

/// Shard `s0` (with the catalog) on the publisher, `s1` on the subscriber, a seeded tenant
/// placed on `s0`, and the move use cases over every PostgreSQL adapter.
struct Online<'a> {
    source: &'a PairShard,
    destination: &'a PairShard,
    tenant: TenantId,
    org: OrgId,
    moves: TenantMoves,
    store: Arc<PgMoveStore>,
    mover: Arc<PgTenantMover>,
}

impl<'a> Online<'a> {
    async fn new(pair: &Pair, source: &'a PairShard, destination: &'a PairShard) -> Self {
        replication_role(&pair.publisher, source).await;
        let x = tenant(0x7101);
        seed(&source.db, x, 3).await;
        // No webhook dispatcher runs here: with an active subscription the drain would wait
        // for one to dispatch the tenant's events.
        exec(
            &source.url,
            "UPDATE webhook_subscriptions SET status = 'disabled', disabled_reason = 'owner'",
        )
        .await;
        let catalog = CatalogDb::connect_lazy(&DbSettings {
            url: source.url.clone(),
            max_connections: 4,
        })
        .unwrap();
        catalog.migrate().await.unwrap();
        let ids = Arc::new(UuidV7Ids);
        let directory = PgTenantDirectory::new(&catalog, ids.clone());
        for id in ["s0", "s1"] {
            directory
                .register_shard(&ShardInfo::open(shard(id)))
                .await
                .unwrap();
        }
        sqlx::query(
            "INSERT INTO rustdrive_catalog.tenant_placements
                 (tenant_id, org_id, short_id, shard_id, state)
             SELECT id, org_id, short_id, 's0', 'active' FROM tenants WHERE id = $1",
        )
        .bind(x.as_uuid())
        .execute(source.db.pool())
        .await
        .unwrap();
        let org = OrgId::new(format!("org-{}", x.as_uuid().simple()));
        let mover = Arc::new(PgTenantMover::new(
            BTreeMap::from([
                (shard("s0"), mover_shard_of(&source.url).await),
                (shard("s1"), mover_shard_of(&destination.url).await),
            ]),
            Duration::from_hours(1),
        ));
        let store = Arc::new(PgMoveStore::new(&catalog));
        let deps = MoveDeps {
            directory: Arc::new(directory),
            store: store.clone(),
            control: Arc::new(
                PgShardMoveControl::new([
                    (shard("s0"), source.db.clone()),
                    (shard("s1"), destination.db.clone()),
                ])
                .without_outbox_relay(),
            ),
            mover: mover.clone(),
            replicator: Arc::new(replicator(source, destination)),
            verifier: Arc::new(verifier_over(&[
                ("s0", &source.db),
                ("s1", &destination.db),
            ])),
            clock: Arc::new(SystemClock),
            ids,
        };
        let settings = MoveSettings {
            poll: Duration::from_millis(50),
            online: OnlineSettings {
                recheck: Duration::from_millis(500),
                verify_chunk_rows: 2,
                ..OnlineSettings::default()
            },
            ..MoveSettings::default()
        };
        Self {
            source,
            destination,
            tenant: x,
            org,
            moves: TenantMoves::new(deps, settings),
            store,
            mover,
        }
    }

    async fn start(&self, verify: VerifyMode) -> TenantMove {
        let request = MoveRequest {
            mode: MoveModeRequest::Online,
            verify: Some(verify),
            force: false,
        };
        let to = shard("s1");
        let started = self.moves.start_with(&self.org, &to, &request, "test");
        started.await.unwrap()
    }

    /// Steps `m` until it reaches `step` (before running it).
    async fn until(&self, m: &TenantMove, step: MoveStep) -> TenantMove {
        let runner = self.moves.mover("test");
        let deadline = Instant::now() + WAIT;
        let mut current = m.clone();
        while current.step != step {
            assert!(Instant::now() < deadline, "stuck at {current:?}");
            assert!(!current.step.is_finished(), "{current:?}");
            let Some(claimed) = runner.claim(Some(m.id)).await.unwrap() else {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            };
            current = match runner.step(&claimed).await.unwrap() {
                Progress::Continue(next) | Progress::Rest(next) => next,
                Progress::Wait(pause) => {
                    tokio::time::sleep(pause).await;
                    claimed
                }
                Progress::LeaseLost => panic!("lease lost"),
            };
            self.store_release(&current).await;
        }
        current
    }

    async fn store_release(&self, m: &TenantMove) {
        use rustdrive_application::ports::tenant_moves::MoveStore as _;
        self.store.release(m.id, "test").await.unwrap();
    }

    /// Drives `m` until it cuts over, aborts or finishes, following it while it waits.
    async fn rest(&self, m: &TenantMove) -> TenantMove {
        let runner = self.moves.mover("test");
        let deadline = Instant::now() + WAIT;
        loop {
            let current = match runner.drive(Some(m.id)).await.unwrap() {
                Some(rested) => rested,
                None => self.moves.get(m.id).await.unwrap().unwrap(),
            };
            if current.step.is_finished() || current.step >= MoveStep::CleanupPending {
                return current;
            }
            assert!(Instant::now() < deadline, "stuck at {current:?}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Runs `sql` on the source in one transaction entered through the tenant gate.
    async fn write(&self, sql: &str) {
        assert_eq!(
            self.try_write(sql).await,
            Some(true),
            "the source is active"
        );
    }

    /// [`Online::write`] as the tenant's requests see it: `Some(true)` written,
    /// `Some(false)` refused while fenced (nothing written), `None` once the source no longer
    /// holds the tenant.
    async fn try_write(&self, sql: &str) -> Option<bool> {
        let mut conn = PgConnection::connect(&self.source.url).await.unwrap();
        let mut tx = conn.begin().await.unwrap();
        let entered: Result<String, _> = sqlx::query_scalar("SELECT rustdrive_enter_tenant($1, 1)")
            .bind(self.tenant.as_uuid())
            .fetch_one(&mut *tx)
            .await;
        match entered {
            Ok(state) if state == "active" => {}
            Ok(_) => return Some(false),
            Err(err) => {
                let code = err
                    .as_database_error()
                    .and_then(sqlx::error::DatabaseError::code);
                assert_eq!(code.as_deref(), Some("RD001"), "{err}");
                return None;
            }
        }
        let sql = sql.replace("{tenant}", &self.tenant.as_uuid().to_string());
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        Some(true)
    }

    /// The source's audit writer chains every queued event until `stop`, as its worker does.
    fn auditor(&self, stop: Arc<AtomicBool>) -> tokio::task::JoinHandle<()> {
        let db = self.source.db.clone();
        tokio::spawn(async move {
            while !stop.load(Ordering::Acquire) {
                chain(&db).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
    }

    /// Waits until `sql` (a boolean query) holds on the destination.
    async fn on_destination(&self, sql: &str) {
        let sql = sql.replace("{tenant}", &self.tenant.as_uuid().to_string());
        let deadline = Instant::now() + WAIT;
        loop {
            let mut conn = PgConnection::connect(&self.destination.url).await.unwrap();
            let holds: bool = sqlx::query_scalar(AssertSqlSafe(sql.clone()))
                .fetch_one(&mut conn)
                .await
                .unwrap();
            if holds {
                return;
            }
            assert!(Instant::now() < deadline, "never on the destination: {sql}");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

/// The shard at `url` as the mover reaches it: the API role and the audit writer role.
async fn mover_shard_of(url: &str) -> MoverShard {
    MoverShard {
        api: pool_as(url, "rustdrive_api").await,
        audit: pool_as(url, "rustdrive_audit_writer").await,
    }
}

async fn pool_as(url: &str, role: &'static str) -> sqlx::PgPool {
    sqlx::postgres::PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                sqlx::Executor::execute(conn, AssertSqlSafe(format!("SET ROLE {role}"))).await?;
                Ok(())
            })
        })
        .connect(url)
        .await
        .unwrap()
}

fn replicator(source: &PairShard, destination: &PairShard) -> PgTenantReplicator {
    let shards = BTreeMap::from([
        (
            shard("s0"),
            ReplicationShard::connect_lazy(&source.url, Some(Pair::replication_url(&source.name)))
                .unwrap(),
        ),
        (
            shard("s1"),
            ReplicationShard::connect_lazy(&destination.url, None).unwrap(),
        ),
    ]);
    let settings = ReplicatorSettings {
        allow_insecure_transport: true,
        failover: false,
    };
    PgTenantReplicator::new(shards, settings)
}

/// The replication role on the publisher server, with its grants in `db` (L12).
async fn replication_role(admin: &str, db: &PairShard) {
    exec(
        admin,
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
    exec(&db.url, "SELECT rustdrive_grant_replication()").await;
}

fn post_verify(m: &TenantMove) -> Value {
    m.verification.as_ref().unwrap()["post_verify"].clone()
}

/// The tenant writes through the gate (a balance update, a renamed folder, an audited event)
/// every 50 ms until `stop` or the cut-over; how many writes were committed.
async fn writer(online: &Online<'_>, stop: Arc<AtomicBool>) -> u32 {
    let mut written = 0;
    while !stop.load(Ordering::Acquire) {
        let n = written + 1;
        let sql = format!(
            "UPDATE tenant_credits SET balance = balance + 1 WHERE tenant_id = '{{tenant}}';
             UPDATE nodes SET name = 'renamed {n}'
             WHERE tenant_id = '{{tenant}}' AND kind = 'folder' AND nlevel(path) = 2;
             INSERT INTO events (tenant_id, actor_id, kind, payload, audited)
             VALUES ('{{tenant}}', 'eve', 'authz.denied', '{{\"n\": {n}}}', true)"
        );
        match online.try_write(&sql).await {
            Some(true) => written += 1,
            Some(false) => {}
            None => break,
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    written
}

/// Tasks 4.1–4.3: an incremental move of a writing tenant walks pass 1 while it writes and
/// passes 2 and 3.
#[tokio::test(flavor = "multi_thread")]
async fn an_incremental_move_of_a_writing_tenant_passes_the_three_passes() {
    const TEST: &str = "an_incremental_move_of_a_writing_tenant_passes_the_three_passes";
    let Some(pair) = Pair::or_skip(TEST) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let (source, destination) = pair.shards().await;
    let scenario = async {
        let online = Online::new(&pair, &source, &destination).await;
        incremental_scenario(&online).await;
    };
    Box::pin(finally(scenario, remove(&source, &destination))).await;
}

async fn incremental_scenario(online: &Online<'_>) {
    let stop = Arc::new(AtomicBool::new(false));
    let auditor = online.auditor(stop.clone());
    let started = online.start(VerifyMode::Incremental).await;
    let (rested, written) = tokio::join!(
        async {
            let at = online.until(&started, MoveStep::Quiescing).await;
            let rested = online.rest(&at).await;
            stop.store(true, Ordering::Release);
            rested
        },
        writer(online, stop.clone()),
    );
    auditor.await.unwrap();
    assert!(written > 0);
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    let replication = rested.replication.clone().unwrap();
    assert!(
        replication["pass1"]["table"].is_null(),
        "walked: {replication}"
    );
    assert!(replication["pass1"]["chunks"].as_u64().unwrap() > 0);
    let report = rested.verification.clone().unwrap();
    assert_eq!(report["mode"], "incremental", "{report}");
    assert_eq!(post_verify(&rested)["result"], "matched", "{report}");
    assert!(!source_held(&rested));
}

/// Task 4.2: a row the apply wrote, altered on the destination, fails pass 2 naming its table.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_altered_on_the_destination_after_the_apply_fails_pass_2() {
    const TEST: &str = "a_row_altered_on_the_destination_after_the_apply_fails_pass_2";
    let Some(pair) = Pair::or_skip(TEST) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let (source, destination) = pair.shards().await;
    let scenario = async {
        let online = Online::new(&pair, &source, &destination).await;
        altered_scenario(&online).await;
    };
    Box::pin(finally(scenario, remove(&source, &destination))).await;
}

async fn altered_scenario(online: &Online<'_>) {
    let started = online.start(VerifyMode::Incremental).await;
    let at = online.until(&started, MoveStep::Quiescing).await;
    online
        .write("UPDATE tenant_credits SET balance = 4242 WHERE tenant_id = '{tenant}'")
        .await;
    online
        .on_destination(
            "SELECT EXISTS (SELECT FROM tenant_credits
                            WHERE tenant_id = '{tenant}' AND balance = 4242)",
        )
        .await;
    // Someone changes the row on the destination behind the apply's back.
    exec(
        &online.destination.url,
        &format!(
            "SET session_replication_role = replica;
             UPDATE tenant_credits SET balance = 1 WHERE tenant_id = '{}'",
            online.tenant.as_uuid()
        ),
    )
    .await;
    let aborted = online.rest(&at).await;
    assert_eq!(aborted.step, MoveStep::Aborted, "{aborted:?}");
    let error = aborted.error.unwrap();
    assert!(error.contains("tenant_credits"), "{error}");
    let report = aborted.verification.unwrap();
    assert!(
        report["pass2"]["applied_rows"].as_u64().unwrap() >= 1,
        "{report}"
    );
}

/// Task 4.2: an event that arrives without `moved_in` fails pass 2.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_arriving_without_moved_in_fails_pass_2() {
    const TEST: &str = "an_event_arriving_without_moved_in_fails_pass_2";
    let Some(pair) = Pair::or_skip(TEST) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let (source, destination) = pair.shards().await;
    let scenario = async {
        let online = Online::new(&pair, &source, &destination).await;
        not_moved_in_scenario(&online).await;
    };
    Box::pin(finally(scenario, remove(&source, &destination))).await;
}

async fn not_moved_in_scenario(online: &Online<'_>) {
    let stop = Arc::new(AtomicBool::new(false));
    let auditor = online.auditor(stop.clone());
    let started = online.start(VerifyMode::Incremental).await;
    let at = online.until(&started, MoveStep::Quiescing).await;
    exec(
        &online.destination.url,
        "ALTER TABLE events DISABLE TRIGGER events_mark_moved_in",
    )
    .await;
    online
        .write(
            "INSERT INTO events (tenant_id, actor_id, kind, payload, audited)
             VALUES ('{tenant}', 'eve', 'authz.denied', '{}', true)",
        )
        .await;
    let aborted = online.rest(&at).await;
    stop.store(true, Ordering::Release);
    auditor.await.unwrap();
    assert_eq!(aborted.step, MoveStep::Aborted, "{aborted:?}");
    let error = aborted.error.unwrap();
    assert!(error.contains("not moved_in"), "{error}");
}

/// Task 4.2: an event numbered below `verified_seq` that commits after pass 1 walked `events`
/// (sequence order is not commit order) and arrives without `moved_in` fails pass 2.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_event_below_verified_seq_arriving_without_moved_in_fails_pass_2() {
    const TEST: &str = "a_late_event_below_verified_seq_arriving_without_moved_in_fails_pass_2";
    let Some(pair) = Pair::or_skip(TEST) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let (source, destination) = pair.shards().await;
    let scenario = async {
        let online = Online::new(&pair, &source, &destination).await;
        late_event_scenario(&online).await;
    };
    Box::pin(finally(scenario, remove(&source, &destination))).await;
}

/// Inserts an event of the tenant through the gate in a transaction of `conn` left open;
/// returns the transaction and the event's `seq`.
async fn open_event<'c>(
    online: &Online<'_>,
    conn: &'c mut PgConnection,
) -> (sqlx::Transaction<'c, sqlx::Postgres>, i64) {
    let mut tx = conn.begin().await.unwrap();
    let state: String = sqlx::query_scalar("SELECT rustdrive_enter_tenant($1, 1)")
        .bind(online.tenant.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(state, "active");
    let seq: i64 = sqlx::query_scalar(
        "INSERT INTO events (tenant_id, actor_id, kind, payload, audited)
         VALUES ($1, 'eve', 'authz.denied', '{}', true) RETURNING seq",
    )
    .bind(online.tenant.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    (tx, seq)
}

async fn late_event_scenario(online: &Online<'_>) {
    let stop = Arc::new(AtomicBool::new(false));
    let auditor = online.auditor(stop.clone());
    let started = online.start(VerifyMode::Incremental).await;
    // After the slot exists (its creation waits for running transactions): an event takes
    // its number in a transaction left open, a later one commits first.
    let catching_up = online.until(&started, MoveStep::CatchingUp).await;
    let mut held = PgConnection::connect(&online.source.url).await.unwrap();
    let (late, late_seq) = open_event(online, &mut held).await;
    online
        .write(
            "INSERT INTO events (tenant_id, actor_id, kind, payload, audited)
             VALUES ('{tenant}', 'eve', 'authz.denied', '{}', true)",
        )
        .await;
    let at = online.until(&catching_up, MoveStep::Quiescing).await;
    let verified = at.replication.as_ref().unwrap()["pass1"]["verified_seq"].as_i64();
    assert!(
        verified.is_some_and(|v| v > late_seq),
        "{verified:?} {late_seq}"
    );

    // The late event commits and arrives without moved_in.
    exec(
        &online.destination.url,
        "ALTER TABLE events DISABLE TRIGGER events_mark_moved_in",
    )
    .await;
    late.commit().await.unwrap();
    online
        .on_destination(&format!(
            "SELECT EXISTS (SELECT FROM events WHERE tenant_id = '{{tenant}}' AND seq = {late_seq})"
        ))
        .await;
    let aborted = online.rest(&at).await;
    stop.store(true, Ordering::Release);
    auditor.await.unwrap();
    assert_late_event_failed(&aborted, late_seq);
}

/// Pass 2 aborted `m`, having checked `moved_in` from just below the late event.
fn assert_late_event_failed(m: &TenantMove, late_seq: i64) {
    assert_eq!(m.step, MoveStep::Aborted, "{m:?}");
    let error = m.error.as_deref().unwrap_or_default();
    assert!(error.contains("not moved_in"), "{error}");
    let report = m.verification.as_ref().unwrap();
    let after = report["pass2"]["moved_in_after"].as_i64();
    assert_eq!(after, Some(late_seq - 1), "{report}");
}

/// Task 4.3: a change the destination dropped without logging it passes pass 2 and fails
/// pass 3, which holds the source rows from the departed purge until an operator releases
/// them.
#[tokio::test(flavor = "multi_thread")]
async fn a_suppressed_change_fails_pass_3_and_holds_the_source_until_released() {
    const TEST: &str = "a_suppressed_change_fails_pass_3_and_holds_the_source_until_released";
    let Some(pair) = Pair::or_skip(TEST) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let (source, destination) = pair.shards().await;
    let scenario = async {
        let online = Online::new(&pair, &source, &destination).await;
        suppressed_scenario(&online).await;
    };
    Box::pin(finally(scenario, remove(&source, &destination))).await;
}

async fn suppressed_scenario(online: &Online<'_>) {
    let started = online.start(VerifyMode::Incremental).await;
    let at = online.until(&started, MoveStep::Quiescing).await;
    // The destination drops updates of `tenant_credits` and logs no key for them.
    exec(
        &online.destination.url,
        "CREATE FUNCTION ov_drop_update() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN RETURN NULL; END $$;
         CREATE TRIGGER ov_drop_update BEFORE UPDATE ON tenant_credits
             FOR EACH ROW EXECUTE FUNCTION ov_drop_update();
         ALTER TABLE tenant_credits ENABLE REPLICA TRIGGER ov_drop_update;
         ALTER TABLE tenant_credits DISABLE TRIGGER rustdrive_move_track_applied",
    )
    .await;
    online
        .write("UPDATE tenant_credits SET balance = 777 WHERE tenant_id = '{tenant}'")
        .await;
    let rested = online.rest(&at).await;
    assert_eq!(
        rested.step,
        MoveStep::CleanupPending,
        "pass 2 passed: {rested:?}"
    );
    let post = post_verify(&rested);
    assert_eq!(post["result"], "mismatch", "{post}");
    assert_eq!(post["tables"], json!(["tenant_credits"]));
    assert!(source_held(&rested));
    held_until_released(online).await;
}

/// Long past the retention, the departed purge leaves the held rows and a new move is
/// refused; once released, the purge deletes them.
async fn held_until_released(online: &Online<'_>) {
    set_residency(
        &online.source.db,
        online.tenant,
        "departed",
        Duration::from_hours(48),
    )
    .await;
    let purge = DepartedPurge::new(online.mover.clone(), shard("s0"), 100)
        .holding_sources(online.store.clone());
    purge_once(&purge).await;
    assert_eq!(credits(&online.source.db, online.tenant).await, Some(777));
    let request = MoveRequest {
        mode: MoveModeRequest::Online,
        verify: None,
        force: false,
    };
    let back = shard("s0");
    let again = online
        .moves
        .start_with(&online.org, &back, &request, "test");
    assert!(again.await.unwrap_err().is(ErrorCode::Conflict));

    let released = online
        .moves
        .release_source(&online.org, "op")
        .await
        .unwrap();
    assert!(!source_held(&released));
    purge_once(&purge).await;
    assert_eq!(credits(&online.source.db, online.tenant).await, None);
}

async fn purge_once(purge: &DepartedPurge) {
    let lock = FakeSingletonLock::default();
    let mut guard = lock.try_acquire(purge.name()).await.unwrap().unwrap();
    purge.tick(guard.as_mut()).await.unwrap();
}

async fn credits(db: &Database, tenant: TenantId) -> Option<i64> {
    sqlx::query_scalar("SELECT balance FROM tenant_credits WHERE tenant_id = $1")
        .bind(tenant.as_uuid())
        .fetch_optional(db.pool())
        .await
        .unwrap()
}

/// L15: `--verify full` checks every table under the fence and runs neither pass 1 nor 3.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_verified_in_full_runs_neither_pass_1_nor_pass_3() {
    const TEST: &str = "a_move_verified_in_full_runs_neither_pass_1_nor_pass_3";
    let Some(pair) = Pair::or_skip(TEST) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let (source, destination) = pair.shards().await;
    let scenario = async {
        let online = Online::new(&pair, &source, &destination).await;
        full_scenario(&online).await;
    };
    Box::pin(finally(scenario, remove(&source, &destination))).await;
}

async fn full_scenario(online: &Online<'_>) {
    let started = online.start(VerifyMode::Full).await;
    let rested = online.rest(&started).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{:?}", rested.error);
    let replication = rested.replication.clone().unwrap_or_default();
    assert!(
        replication["pass1"]["started"].as_bool() != Some(true),
        "{replication}"
    );
    let report = rested.verification.clone().unwrap();
    assert_eq!(report["mode"], "full");
    assert_eq!(post_verify(&rested)["result"], "skipped");
}
