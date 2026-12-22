//! `PgTenantReplicator` (phase 9, W2-LOGICAL, tasks 2.1–2.4; decisions L2–L5, L8, L10–L13)
//! on migrated shard databases.
//!
//! On one ordinary server (`RUSTDRIVE_TEST_DATABASE_URL`, a superuser; no logical replication
//! needed, because nothing subscribes):
//! - `start` refuses a publication whose read-back differs from the manifest (a missing table,
//!   an extra table, a wrong filter, a column list, a published schema, `truncate` published,
//!   `FOR ALL TABLES`), a destination already holding the tenant, and an unverified transport,
//!   before any subscription exists;
//! - the probe reports the server's `wal_level` and `max_slot_wal_keep_size` as they are, names
//!   a missing replication URL, and answers 503 for an unreachable shard.
//!
//! On two `wal_level = logical` servers (`scripts/pg_logical_pair.sh up`, then `env`:
//! `RUSTDRIVE_LOGICAL_PUBLISHER_URL`, `RUSTDRIVE_LOGICAL_SUBSCRIBER_URL`,
//! `RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO`, and `RUSTDRIVE_LOGICAL_{PUBLISHER,SUBSCRIBER}_CTL`
//! for the teardown test), with the isolation-sweep seed (`moves_support/every_kind.sql`,
//! tenants X and Y on the source, Z on the destination):
//! - `start` publishes and subscribes, every table reaches `ready`, writes to X during the sync
//!   arrive, no row of Y arrives, Z is untouched, events arrive `moved_in`;
//! - a marker is reported applied only once every earlier change of X is visible, never while
//!   the subscription is disabled; the applied-key log holds only changes made while tracking;
//! - teardown from either side with the other server stopped, then from the other side, leaves
//!   no publication, subscription, main slot, table-sync slot or record;
//! - a `start` interrupted before the source records the subscription leaves it disabled with
//!   no table-sync slot, and is aborted or resumed cleanly; a resumed `start` never re-enables
//!   a subscription disabled since;
//! - a source teardown without the right to drop slots fails naming the step and SQLSTATE;
//! - a table sync stopped by a worker meeting its own stale table-sync slot (task 8.4, L10)
//!   completes once `enable` restarts it; `enable` drops such a slot of an unfinished table
//!   before any worker meets it, terminating a walsender still holding it first, and leaves a
//!   slot with the same OIDs of another subscriber alone; after a subscriber crash mid-sync
//!   (its `crash` control) the sync completes within a few restarts and the rows arrive whole;
//! - the probe passes on a prepared pair and names each prerequisite taken away (the server
//!   version excepted: it cannot be changed under a running server, so only its report is
//!   checked).
//!
//! Each test skips when its variables are unset (`online-move.yml` requires them). The logical
//! tests share two servers and change server-wide settings, so they run one at a time; each
//! drops the databases (with their subscriptions and slots) it creates.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::collections::BTreeMap;
use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;
use rustdrive_application::ErrorCode;
use rustdrive_application::ports::tenant_moves::MoveId;
use rustdrive_application::ports::tenant_replicator::{
    AppliedOp, Lsn, ObjectKind, Prerequisite, ProbeReport, ReplicatedMove, ReplicationProgress,
    ReplicationSide, SyncSlot, TenantReplicator,
};
use rustdrive_domain::TenantId;
use rustdrive_domain::shard::ShardId;
use rustdrive_postgres::moves::logical::publication::{self, published_tables};
use rustdrive_postgres::moves::manifest::{MANIFEST, Rule};
use rustdrive_postgres::moves::{PgTenantReplicator, ReplicationShard, ReplicatorSettings};
use rustdrive_postgres::{Database, DbSettings};
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use uuid::Uuid;

use moves_support::{seed, shard_db, tenant};

const PUBLISHER_URL: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_URL";
const SUBSCRIBER_URL: &str = "RUSTDRIVE_LOGICAL_SUBSCRIBER_URL";
const PUBLISHER_CONNINFO: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO";
const PUBLISHER_CTL: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_CTL";
const SUBSCRIBER_CTL: &str = "RUSTDRIVE_LOGICAL_SUBSCRIBER_CTL";

/// The replication role of L12, created on the publisher server by these tests.
const ROLE: &str = "rustdrive_replication";

/// How long a replication step may take before the test fails.
const WAIT: Duration = Duration::from_secs(180);
/// How long a copied table may lack its slot before the mover gives the move up (`SLOTLESS_MIN_GRACE`).
const SLOTLESS: Duration = Duration::from_secs(30);

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const X: u128 = 0x9001;
const Y: u128 = 0x9002;
const Z: u128 = 0x9003;
const W: u128 = 0x9004;

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// A `skipping` line, which `scripts/run_named_tests.sh` turns into a failure.
fn skip(test: &str, unset: &str) {
    eprintln!("skipping {test}: {unset} not set");
}

fn s(id: &str) -> ShardId {
    ShardId::parse(id).unwrap()
}

/// `url` with its database name replaced.
fn with_database(url: &str, name: &str) -> String {
    let (base, _) = url.rsplit_once('/').unwrap();
    format!("{base}/{name}")
}

/// Runs `body`, then `after` even when `body` panics.
async fn finally<T>(body: impl Future<Output = T>, after: impl Future<Output = ()>) -> T {
    let outcome = AssertUnwindSafe(body).catch_unwind().await;
    after.await;
    outcome.unwrap_or_else(|panic| resume_unwind(panic))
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

async fn scalar<T>(url: &str, sql: &str) -> T
where
    (T,): for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow>,
    T: Send + Unpin,
{
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_one(&mut conn)
        .await
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
}

fn replicated(tenant: TenantId) -> ReplicatedMove {
    ReplicatedMove {
        id: MoveId(Uuid::new_v4()),
        tenant,
        from: s("s0"),
        to: s("s1"),
    }
}

/// The replicator over `source` (as `s0`, reached by subscriptions through
/// `replication_url`) and `destination` (as `s1`).
fn replicator(
    source: &str,
    destination: &str,
    replication_url: Option<String>,
    allow_insecure_transport: bool,
) -> PgTenantReplicator {
    let shards = BTreeMap::from([
        (
            s("s0"),
            ReplicationShard::connect_lazy(source, replication_url).unwrap(),
        ),
        (
            s("s1"),
            ReplicationShard::connect_lazy(destination, None).unwrap(),
        ),
    ]);
    let settings = ReplicatorSettings {
        allow_insecure_transport,
        failover: false,
    };
    PgTenantReplicator::new(shards, settings)
}

/// The replication objects (records aside) `r` lists on `shard`.
async fn objects(r: &PgTenantReplicator, shard: &str) -> Vec<(ObjectKind, String)> {
    r.list_objects(&s(shard))
        .await
        .unwrap()
        .into_iter()
        .map(|o| (o.kind, o.name))
        .collect()
}

// ---------------------------------------------------------------------------------------------
// One ordinary server.
// ---------------------------------------------------------------------------------------------

/// Task 2.1 (L3): `start` reads the publication back and refuses each kind of difference
/// before subscribing, and refuses a destination holding the tenant before publishing.
#[tokio::test]
async fn start_refuses_a_misdefined_publication_and_a_destination_holding_the_tenant() {
    let (Some(source), Some(destination)) = (shard_db().await, shard_db().await) else {
        skip(
            "start_refuses_a_misdefined_publication_and_a_destination_holding_the_tenant",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let x = tenant(X);
    seed(&source, x, 1).await;
    let url = Some("postgres://rustdrive_replication@127.0.0.1:1/x?sslmode=disable".to_owned());
    let r = replicator(&source.url, &destination.url, url.clone(), true);
    exec(&source.url, "CREATE SCHEMA lm_scratch").await;
    let labels_columns = format!(
        "ADD TABLE labels (tenant_id, id) WHERE (tenant_id = '{}')",
        x.as_uuid()
    );
    // Each change, appended to `ALTER PUBLICATION <name>`, and the difference it makes.
    let cases: [(&[&str], &str); 6] = [
        (&["DROP TABLE nodes"], "table nodes is missing"),
        (
            &["ADD TABLE relationship_outbox"],
            "table relationship_outbox is not in the manifest",
        ),
        (
            &[
                "DROP TABLE events",
                "ADD TABLE events WHERE (tenant_id IS NOT NULL)",
            ],
            "table events has the filter (tenant_id IS NOT NULL)",
        ),
        (
            &["DROP TABLE labels", &labels_columns],
            "table labels has the filter column list",
        ),
        (
            &["ADD TABLES IN SCHEMA lm_scratch"],
            "it publishes schemas lm_scratch",
        ),
        (
            &["SET (publish = 'insert, update, delete, truncate')"],
            "it publishes truncate",
        ),
    ];
    for (changes, problem) in cases {
        let m = replicated(x);
        let mut conn = PgConnection::connect(&source.url).await.unwrap();
        publication::create(&mut conn, &m.name(), x).await.unwrap();
        for change in changes {
            exec(
                &source.url,
                &format!("ALTER PUBLICATION {} {change}", m.name()),
            )
            .await;
        }
        assert_refused(&r, &m, problem).await;
    }
    // A publication of every table under the move's name.
    let m = replicated(x);
    let all = format!("CREATE PUBLICATION {} FOR ALL TABLES", m.name());
    exec(&source.url, &all).await;
    assert_refused(&r, &m, "it publishes all tables").await;

    // A replication URL that does not verify the server is refused before anything is made.
    let strict = replicator(&source.url, &destination.url, url, false);
    let err = strict.start(&replicated(x)).await.unwrap_err();
    assert!(
        err.detail().contains("sslmode=verify-full"),
        "{}",
        err.detail()
    );

    // The destination holds the tenant: refused before the source publishes anything.
    seed(&destination, x, 1).await;
    let err = r.start(&replicated(x)).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict);
    assert!(
        err.detail().contains("already holds rows"),
        "{}",
        err.detail()
    );
    assert!(err.detail().contains("tenants"), "{}", err.detail());
    assert_eq!(objects(&r, "s0").await, []);
}

/// `start` refuses `m`'s publication naming `problem`, before anything subscribes; both
/// teardowns then leave nothing.
async fn assert_refused(r: &PgTenantReplicator, m: &ReplicatedMove, problem: &str) {
    let err = r.start(m).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Conflict, "{problem}");
    assert!(
        err.detail().contains(problem),
        "{problem}: {}",
        err.detail()
    );
    assert!(
        !objects(r, "s1")
            .await
            .iter()
            .any(|(kind, _)| *kind == ObjectKind::Subscription),
        "nothing subscribed"
    );
    r.teardown(&s("s0"), ReplicationSide::Source, m.id)
        .await
        .unwrap();
    r.teardown(&s("s1"), ReplicationSide::Destination, m.id)
        .await
        .unwrap();
    assert_eq!(objects(r, "s0").await, []);
    assert_eq!(objects(r, "s1").await, []);
}

/// Task 2.4 (L13): the probe reports what the server runs with; a missing replication URL
/// and an unreachable shard are never a pass.
#[tokio::test]
async fn the_probe_reports_an_ordinary_servers_settings() {
    let (Some(source), Some(destination)) = (shard_db().await, shard_db().await) else {
        skip(
            "the_probe_reports_an_ordinary_servers_settings",
            "RUSTDRIVE_TEST_DATABASE_URL is",
        );
        return;
    };
    let r = replicator(&source.url, &destination.url, None, false);
    let report = r.probe(&s("s0"), &s("s1")).await.unwrap();
    let wal_level: String = scalar(&source.url, "SHOW wal_level").await;
    let keep: i64 = scalar(
        &source.url,
        "SELECT setting::bigint FROM pg_settings WHERE name = 'max_slot_wal_keep_size'",
    )
    .await;
    let found = |item| {
        report
            .checks
            .iter()
            .find(|c| c.item == item && c.shard == s("s0"))
            .unwrap()
    };
    assert_eq!(found(Prerequisite::WalLevel).found, wal_level);
    assert_eq!(found(Prerequisite::WalLevel).ok, wal_level == "logical");
    assert_eq!(found(Prerequisite::WalRetention).ok, keep > 0);
    assert!(!found(Prerequisite::ReplicationUrl).ok);
    assert!(!found(Prerequisite::Transport).ok);
    assert!(!report.ready());
    assert!(
        report
            .describe_missing()
            .contains("s0: replication_url (not configured)"),
        "{}",
        report.describe_missing()
    );
    assert_eq!(report.unchecked().count(), 0, "every prerequisite checked");

    let unreachable = replicator(
        &source.url,
        "postgres://rustdrive@127.0.0.1:1/x",
        None,
        false,
    );
    let err = unreachable.probe(&s("s0"), &s("s1")).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::ShardUnavailable);
}

// ---------------------------------------------------------------------------------------------
// Two logical servers.
// ---------------------------------------------------------------------------------------------

/// The logical pair from the environment.
#[derive(Debug, Clone)]
struct Pair {
    publisher: String,
    subscriber: String,
    /// The publisher as the subscriber server reaches it: `host` and `port`.
    host: String,
    port: String,
}

impl Pair {
    fn or_skip(test: &str) -> Option<Self> {
        let pair = (|| {
            let conninfo = var(PUBLISHER_CONNINFO)?;
            let field = |key: &str| {
                conninfo
                    .split_whitespace()
                    .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
                    .map(str::to_owned)
            };
            Some(Self {
                publisher: var(PUBLISHER_URL)?,
                subscriber: var(SUBSCRIBER_URL)?,
                host: field("host")?,
                port: field("port").unwrap_or_else(|| "5432".to_owned()),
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

    /// How the subscriber reaches database `db` on the publisher as the replication role.
    fn replication_url(&self, db: &str) -> String {
        format!(
            "postgres://{ROLE}:{ROLE}@{}:{}/{db}?sslmode=disable",
            self.host, self.port
        )
    }
}

/// A unique database name of lowercase letters, digits and underscores.
fn unique() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "lm_{}_{}_{}",
        std::process::id(),
        nanos % 1_000_000_000,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// A migrated shard database on the server `admin` reaches.
struct Shard {
    admin: String,
    name: String,
    url: String,
    db: Database,
}

impl Shard {
    async fn new(admin: &str) -> Self {
        let name = unique();
        exec(admin, &format!("CREATE DATABASE {name}")).await;
        let url = with_database(admin, &name);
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

    /// Drops the database with its subscriptions (detached first) and the slots it holds.
    async fn remove(&self) {
        let Self {
            admin,
            name,
            url,
            db,
            ..
        } = self;
        db.pool().close().await;
        if let Ok(mut conn) = PgConnection::connect(url).await {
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
        let mut conn = PgConnection::connect(admin).await.unwrap();
        for _ in 0..20 {
            let left: i64 = sqlx::query_scalar(
                "SELECT count(CASE WHEN active THEN pg_terminate_backend(active_pid)
                                   ELSE pg_drop_replication_slot(slot_name) IS NULL END)
                 FROM pg_replication_slots WHERE database = $1",
            )
            .bind(name)
            .fetch_one(&mut conn)
            .await
            .unwrap_or(1);
            if left == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
        sqlx::raw_sql(AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
    }
}

/// The replication role on the publisher server, with its grants in `db` (L12).
async fn replication_role(admin: &str, db: &Shard) {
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
    let granted: i32 = scalar(&db.url, "SELECT rustdrive_grant_replication()").await;
    assert_eq!(granted, 66, "every published table");
}

/// Runs `ctl` with `action` (`start` or `stop`); `true` when it succeeded.
async fn control(ctl: &str, action: &str) -> bool {
    let command = format!("{ctl} {action}");
    tokio::task::spawn_blocking(move || {
        std::process::Command::new("sh")
            .args(["-c", &command])
            .status()
            .is_ok_and(|s| s.success())
    })
    .await
    .unwrap()
}

/// Polls `progress` until every table is ready; fails on a replication error or after
/// [`WAIT`].
async fn wait_ready(r: &PgTenantReplicator, m: &ReplicatedMove) {
    let deadline = Instant::now() + WAIT;
    loop {
        let p = r.progress(m).await.unwrap();
        assert_eq!(p.failure(), None, "{p:?}");
        if p.all_ready() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "tables not ready: {:?}",
            p.tables
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Emits marker `seq` and waits until the destination applied it.
async fn sync_marker(r: &PgTenantReplicator, m: &ReplicatedMove, seq: u32) {
    let lsn = r.emit_marker(m, seq).await.unwrap();
    wait_applied(r, m, lsn).await;
}

/// Waits until the destination applied everything up to `lsn`.
async fn wait_applied(r: &PgTenantReplicator, m: &ReplicatedMove, lsn: Lsn) {
    let deadline = Instant::now() + WAIT;
    while !r.applied_through(m, lsn).await.unwrap() {
        assert!(Instant::now() < deadline, "{lsn} never applied");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Tears down both sides of `m`, the destination first.
async fn teardown_both(r: &PgTenantReplicator, m: &ReplicatedMove) {
    r.teardown(&s("s1"), ReplicationSide::Destination, m.id)
        .await
        .unwrap();
    r.teardown(&s("s0"), ReplicationSide::Source, m.id)
        .await
        .unwrap();
}

/// Neither shard holds a replication object.
async fn assert_nothing_left(r: &PgTenantReplicator) {
    assert_eq!(objects(r, "s0").await, []);
    assert_eq!(objects(r, "s1").await, []);
}

/// A digest of `tenant`'s rows of `table` (`moved_in` left out: the destination sets it).
async fn digest(url: &str, table: &str, key: &str, tenant: TenantId) -> (i64, String) {
    let sql = format!(
        "SELECT count(*), coalesce(md5(string_agg(r::text, ',' ORDER BY r::text)), '')
         FROM (SELECT to_jsonb(t) - 'moved_in' AS r FROM public.{table} t
               WHERE {key} = '{}') AS rows",
        tenant.as_uuid()
    );
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::query_as(AssertSqlSafe(sql))
        .fetch_one(&mut conn)
        .await
        .unwrap()
}

/// Rows of `tenant` in every table with a tenant column on `url`.
async fn tenant_rows(url: &str, tenant: TenantId) -> BTreeMap<&'static str, i64> {
    let mut rows = BTreeMap::new();
    for e in MANIFEST.iter().filter(|e| e.rule != Rule::None) {
        rows.insert(e.table, digest(url, e.table, e.key(), tenant).await.0);
    }
    rows.insert(
        "move_markers",
        digest(url, "move_markers", "tenant_id", tenant).await.0,
    );
    rows
}

/// Tasks 2.2 and 2.3 (L2, L4, L8, L17): an online sync of X with writes during the sync,
/// isolation from Y and Z, `moved_in` events, markers, disable/enable, applied keys, and a
/// clean teardown.
#[tokio::test]
async fn an_online_sync_streams_only_the_tenant_and_markers_follow_its_changes() {
    let test = "an_online_sync_streams_only_the_tenant_and_markers_follow_its_changes";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = sync_scenario(&pair, &source, &destination);
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// A move of tenant X from `source` (`s0`) to `destination` (`s1`).
struct Online<'a> {
    replicator: PgTenantReplicator,
    source: &'a Shard,
    destination: &'a Shard,
    m: ReplicatedMove,
}

impl Online<'_> {
    fn tenant(&self) -> Uuid {
        self.m.tenant.as_uuid()
    }

    /// Runs `sql` on the source, `{t}` standing for the tenant.
    async fn write(&self, sql: &str) {
        exec(
            &self.source.url,
            &sql.replace("{t}", &self.tenant().to_string()),
        )
        .await;
    }

    /// The destination's name of the tenant.
    async fn destination_name(&self) -> String {
        let sql = format!("SELECT name FROM tenants WHERE id = '{}'", self.tenant());
        scalar(&self.destination.url, &sql).await
    }
}

async fn sync_scenario(pair: &Pair, source: &Shard, destination: &Shard) {
    let (moved, stays, resident) = (tenant(X), tenant(Y), tenant(Z));
    seed(&source.db, moved, 3).await;
    seed(&source.db, stays, 3).await;
    seed(&destination.db, resident, 3).await;
    replication_role(&pair.publisher, source).await;
    let resident_before = tenant_rows(&destination.url, resident).await;
    let online = Online {
        replicator: replicator(
            &source.url,
            &destination.url,
            Some(pair.replication_url(&source.name)),
            true,
        ),
        source,
        destination,
        m: replicated(moved),
    };
    sync_with_writes(&online).await;
    track_and_mark(&online).await;
    assert_copied(&online).await;
    let stays_rows = tenant_rows(&destination.url, stays).await;
    assert!(stays_rows.values().all(|n| *n == 0), "{stays_rows:?}");
    assert_eq!(
        tenant_rows(&destination.url, resident).await,
        resident_before
    );
    markers_wait_for_an_enabled_subscription(&online).await;
    tear_down_both(&online).await;
}

/// `start` (twice: idempotent), writes to the tenant while its tables copy, every table
/// `ready`.
async fn sync_with_writes(online: &Online<'_>) {
    let (r, m) = (&online.replicator, &online.m);
    let started = r.start(m).await.unwrap();
    assert_eq!(started.name, m.name());
    assert_eq!(r.start(m).await.unwrap(), started, "a resumed start");
    online
        .write(
            "INSERT INTO groups (tenant_id, id, name, created_by)
                 VALUES ('{t}', gen_random_uuid(), 'during-sync', 'alice');
             UPDATE tenant_credits SET balance = 77 WHERE tenant_id = '{t}';
             DELETE FROM node_stars WHERE tenant_id = '{t}';
             INSERT INTO events (tenant_id, actor_id, kind, payload)
                 VALUES ('{t}', 'alice', 'file.created', '{\"name\": \"b.txt\"}')",
        )
        .await;
    wait_ready(r, m).await;
    let p = r.progress(m).await.unwrap();
    assert_eq!(p.tables.len(), published_tables().len());
    assert!(p.enabled);
    assert!(p.max_retained_wal_bytes.is_some_and(|max| max > 0), "{p:?}");
}

/// Applied keys are logged only once tracking is on: the copy and the writes during the sync
/// are not; a change after it is, and marker 1 covers it.
async fn track_and_mark(online: &Online<'_>) {
    let (r, m) = (&online.replicator, &online.m);
    assert_eq!(r.applied_keys(m).await.unwrap(), []);
    r.start_tracking(m).await.unwrap();
    online
        .write("UPDATE tenants SET name = 'tracked' WHERE id = '{t}'")
        .await;
    sync_marker(r, m, 1).await;
    assert_eq!(online.destination_name().await, "tracked");
    let applied = r.applied_keys(m).await.unwrap();
    assert_eq!(applied.len(), 1, "{applied:?}");
    assert_eq!(
        (applied[0].table.as_str(), applied[0].op),
        ("tenants", AppliedOp::Update)
    );
    let key = serde_json::json!({ "id": online.tenant().to_string() });
    assert_eq!(applied[0].key, key);
}

/// Every published table holds the same rows of the tenant on both sides, and its events
/// arrived `moved_in` while the source's stay as they were.
async fn assert_copied(online: &Online<'_>) {
    let (source, destination) = (&online.source.url, &online.destination.url);
    for (table, key) in published_tables() {
        if table != "move_markers" {
            let want = digest(source, table, key, online.m.tenant).await;
            assert_eq!(
                digest(destination, table, key, online.m.tenant).await,
                want,
                "{table}"
            );
        }
    }
    let events = format!(
        "SELECT count(*), count(*) FILTER (WHERE moved_in) FROM events WHERE tenant_id = '{}'",
        online.tenant()
    );
    let (arrived, moved_in): (i64, i64) = {
        let mut conn = PgConnection::connect(destination).await.unwrap();
        sqlx::query_as(AssertSqlSafe(events.clone()))
            .fetch_one(&mut conn)
            .await
            .unwrap()
    };
    assert!(arrived >= 5 && arrived == moved_in, "{arrived} {moved_in}");
    let at_source = format!("{events} AND moved_in");
    let mut conn = PgConnection::connect(source).await.unwrap();
    let (moved_at_source, _): (i64, i64) = sqlx::query_as(AssertSqlSafe(at_source))
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(moved_at_source, 0);
}

/// Disables the subscription, changes the tenant and emits marker 2: neither the change nor
/// the marker is applied. Returns the marker's position.
async fn marker_while_disabled(online: &Online<'_>) -> Lsn {
    let (r, m) = (&online.replicator, &online.m);
    r.disable(m).await.unwrap();
    online
        .write("UPDATE tenants SET name = 'late' WHERE id = '{t}'")
        .await;
    let lsn = r.emit_marker(m, 2).await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!r.applied_through(m, lsn).await.unwrap());
    assert!(!r.progress(m).await.unwrap().enabled);
    assert_eq!(online.destination_name().await, "tracked");
    lsn
}

/// A marker is never reported applied while the subscription is disabled, and is once it is
/// enabled again, with the change before it visible.
async fn markers_wait_for_an_enabled_subscription(online: &Online<'_>) {
    let (r, m) = (&online.replicator, &online.m);
    let lsn = marker_while_disabled(online).await;
    r.enable(m).await.unwrap();
    wait_applied(r, m, lsn).await;
    assert_eq!(online.destination_name().await, "late");
    assert_eq!(r.progress(m).await.unwrap().failure(), None);
}

/// What each side holds, then nothing after the teardown of both (run twice: idempotent).
async fn tear_down_both(online: &Online<'_>) {
    let (r, m) = (&online.replicator, &online.m);
    let held = [
        ("s0", ObjectKind::Publication),
        ("s0", ObjectKind::Slot),
        ("s1", ObjectKind::Subscription),
        ("s1", ObjectKind::Record),
    ];
    for (shard, kind) in held {
        let objects = objects(r, shard).await;
        assert!(objects.contains(&(kind, m.name())), "{shard}: {objects:?}");
    }
    teardown_both(r, m).await;
    teardown_both(r, m).await;
    assert_nothing_left(r).await;
    for url in [&online.source.url, &online.destination.url] {
        let markers: i64 = scalar(url, "SELECT count(*) FROM move_markers").await;
        assert_eq!(markers, 0);
    }
}

/// Task 2.4 (L11): teardown of one side while the other server is stopped, then of the other
/// side, leaves no replication object on either.
#[tokio::test]
async fn teardown_from_either_side_with_the_other_stopped_leaves_nothing() {
    let test = "teardown_from_either_side_with_the_other_stopped_leaves_nothing";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let (Some(publisher_ctl), Some(subscriber_ctl)) = (var(PUBLISHER_CTL), var(SUBSCRIBER_CTL))
    else {
        skip(test, &format!("{PUBLISHER_CTL} and {SUBSCRIBER_CTL} are"));
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        seed(&source.db, tenant(X), 3).await;
        seed(&source.db, tenant(W), 3).await;
        replication_role(&pair.publisher, &source).await;
        slow_groups_copy(&source, &destination).await;
        let r = replicator(
            &source.url,
            &destination.url,
            Some(pair.replication_url(&source.name)),
            true,
        );
        source_stopped(&r, &pair, [&source, &destination], &publisher_ctl).await;
        destination_stopped(&r, &subscriber_ctl).await;
        let slots = format!(
            "SELECT count(*) FROM pg_replication_slots WHERE database = '{}'",
            source.name
        );
        assert_eq!(
            scalar::<i64>(&pair.publisher, &slots).await,
            0,
            "no slot left"
        );
    };
    finally(body, async {
        control(&publisher_ctl, "start").await;
        control(&subscriber_ctl, "start").await;
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// Slows the copy of `groups` into `destination` (an `ENABLE ALWAYS` trigger fires in table
/// sync) and gives tenant X 100 more groups on `source`, so its sync takes seconds.
async fn slow_groups_copy(source: &Shard, destination: &Shard) {
    exec(
        &destination.url,
        "CREATE FUNCTION lm_slow() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM pg_sleep(0.2); RETURN NEW; END $$;
         CREATE TRIGGER lm_slow BEFORE INSERT ON groups FOR EACH ROW EXECUTE FUNCTION lm_slow();
         ALTER TABLE groups ENABLE ALWAYS TRIGGER lm_slow",
    )
    .await;
    let rows = format!(
        "INSERT INTO groups (tenant_id, id, name, created_by)
         SELECT '{}', gen_random_uuid(), 'slow-' || n, 'alice' FROM generate_series(1, 100) AS n",
        tenant(X).as_uuid()
    );
    exec(&source.url, &rows).await;
}

/// Waits until the table-sync slot of `groups` exists on the source while its rows copy.
async fn wait_sync_slot(publisher: &str, source: &Shard, destination: &Shard, oid: u32) {
    // The slot of `groups` itself, while its rows still copy: another table's sync slot may
    // be gone again by the time the source stops.
    let relid: i64 = scalar(&destination.url, "SELECT 'groups'::regclass::oid::bigint").await;
    let copying = format!(
        "SELECT count(*) FROM pg_subscription_rel
         WHERE srsubid = {oid} AND srrelid = {relid} AND srsubstate = 'd'"
    );
    let slot = format!(
        "SELECT count(*) FROM pg_replication_slots
         WHERE database = '{}' AND slot_name LIKE 'pg\\_{oid}\\_sync\\_{relid}\\_%'
           AND confirmed_flush_lsn IS NOT NULL",
        source.name
    );
    let deadline = Instant::now() + WAIT;
    while scalar::<i64>(publisher, &slot).await == 0
        || scalar::<i64>(&destination.url, &copying).await == 0
    {
        assert!(Instant::now() < deadline, "no table-sync slot of groups");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
/// The source stops mid-sync: the destination tears down alone (the source's teardown is
/// 503, never a pass), the source after it restarts, its table-sync slot included.
async fn source_stopped(r: &PgTenantReplicator, pair: &Pair, shards: [&Shard; 2], ctl: &str) {
    let [source, destination] = shards;
    let (s0, s1) = (s("s0"), s("s1"));
    let m = replicated(tenant(X));
    let started = r.start(&m).await.unwrap();
    wait_sync_slot(
        &pair.publisher,
        source,
        destination,
        started.subscription_oid,
    )
    .await;
    assert!(control(ctl, "stop").await);
    r.teardown(&s1, ReplicationSide::Destination, m.id)
        .await
        .unwrap();
    let down = r
        .teardown(&s0, ReplicationSide::Source, m.id)
        .await
        .unwrap_err();
    assert_eq!(down.code(), ErrorCode::ShardUnavailable);
    assert!(control(ctl, "start").await);
    let left = r.list_objects(&s0).await.unwrap();
    let sync_slot = left
        .iter()
        .find(|o| o.kind == ObjectKind::Slot && o.name.contains("_sync_"));
    assert_eq!(sync_slot.and_then(|o| o.move_id), Some(m.id), "{left:?}");
    assert!(
        left.iter()
            .any(|o| o.name == m.name() && o.kind == ObjectKind::Slot)
    );
    r.teardown(&s0, ReplicationSide::Source, m.id)
        .await
        .unwrap();
    assert_nothing_left(r).await;
}

/// The destination stops: the source tears down alone, the destination after it restarts.
async fn destination_stopped(r: &PgTenantReplicator, subscriber_ctl: &str) {
    let (s0, s1) = (s("s0"), s("s1"));
    let m = replicated(tenant(W));
    r.start(&m).await.unwrap();
    assert!(control(subscriber_ctl, "stop").await);
    r.teardown(&s0, ReplicationSide::Source, m.id)
        .await
        .unwrap();
    assert_eq!(objects(r, "s0").await, []);
    assert!(control(subscriber_ctl, "start").await);
    r.teardown(&s1, ReplicationSide::Destination, m.id)
        .await
        .unwrap();
    assert_eq!(objects(r, "s1").await, []);
    assert_eq!(objects(r, "s0").await, []);
}

/// Task 2.4 (L11): the mover dies after creating the subscription, before the source records
/// its OID. The subscription stays disabled, so no table-sync slot exists that the source
/// could not name; an abort then leaves nothing, and a resumed `start` enables it.
#[tokio::test]
async fn a_start_interrupted_before_the_source_records_the_subscription_leaves_no_sync_slot() {
    let test = "a_start_interrupted_before_the_source_records_the_subscription_leaves_no_sync_slot";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        seed(&source.db, tenant(X), 3).await;
        seed(&source.db, tenant(W), 3).await;
        replication_role(&pair.publisher, &source).await;
        let r = replicator(
            &source.url,
            &destination.url,
            Some(pair.replication_url(&source.name)),
            true,
        );
        // The source refuses to record an OID: `start` stops right after the subscription.
        exec(
            &source.url,
            "CREATE FUNCTION lm_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN RAISE EXCEPTION 'the mover stops here'; END $$;
             CREATE TRIGGER lm_refuse BEFORE UPDATE OF subscription_oid ON move_replication
                 FOR EACH ROW EXECUTE FUNCTION lm_refuse()",
        )
        .await;
        let aborted = replicated(tenant(W));
        interrupted(&r, &pair.publisher, &source, &destination, &aborted).await;
        teardown_both(&r, &aborted).await;
        assert_nothing_left(&r).await;
        assert_eq!(sync_slots(&pair.publisher, &source).await, 0);

        let resumed = replicated(tenant(X));
        interrupted(&r, &pair.publisher, &source, &destination, &resumed).await;
        exec(&source.url, "DROP TRIGGER lm_refuse ON move_replication").await;
        r.start(&resumed).await.unwrap();
        wait_ready(&r, &resumed).await;
        // Resumed again after the subscription was disabled: it stays disabled.
        r.disable(&resumed).await.unwrap();
        r.start(&resumed).await.unwrap();
        assert!(!r.progress(&resumed).await.unwrap().enabled);
        teardown_both(&r, &resumed).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// Table-sync slots of `source`'s database on the publisher.
async fn sync_slots(publisher: &str, source: &Shard) -> i64 {
    let sql = format!(
        "SELECT count(*) FROM pg_replication_slots
         WHERE database = '{}' AND slot_name LIKE 'pg\\_%\\_sync\\_%'",
        source.name
    );
    scalar(publisher, &sql).await
}

/// `start` of `m` fails once the subscription exists: it is disabled, neither shard records
/// its OID, and no table-sync slot appears on the source for a few seconds.
async fn interrupted(
    r: &PgTenantReplicator,
    publisher: &str,
    source: &Shard,
    destination: &Shard,
    m: &ReplicatedMove,
) {
    let err = r.start(m).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::Internal, "{err:?}");
    let sub = format!(
        "SELECT subenabled FROM pg_subscription WHERE subname = '{}'",
        m.name()
    );
    assert!(!scalar::<bool>(&destination.url, &sub).await, "disabled");
    let recorded = "SELECT count(subscription_oid) FROM move_replication";
    for shard in [source, destination] {
        assert_eq!(scalar::<i64>(&shard.url, recorded).await, 0);
    }
    for _ in 0..10 {
        assert_eq!(sync_slots(publisher, source).await, 0, "no table-sync slot");
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Task 2.4 (L11, L12): a `move_admin_url` that may not drop replication slots makes the
/// source's teardown fail naming the step and SQLSTATE, not a retryable 503; with the right,
/// the teardown completes.
#[tokio::test]
async fn a_source_teardown_without_the_replication_privilege_names_the_failure() {
    let test = "a_source_teardown_without_the_replication_privilege_names_the_failure";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let limited = format!("lm_limited_{}", std::process::id());
    let body = async {
        let m = replicated(tenant(X));
        let slot = format!(
            "SELECT pg_create_logical_replication_slot('{}', 'pgoutput')::text",
            m.name()
        );
        scalar::<String>(&source.url, &slot).await;
        exec(
            &source.url,
            &format!(
                "CREATE ROLE {limited} LOGIN PASSWORD '{limited}';
                 GRANT SELECT ON move_replication TO {limited}"
            ),
        )
        .await;
        let (scheme, rest) = source.url.split_once("://").unwrap();
        let (_, host) = rest.rsplit_once('@').unwrap();
        let as_limited = format!("{scheme}://{limited}:{limited}@{host}");
        let r = replicator(&as_limited, &destination.url, None, true);
        let err = r
            .teardown(&s("s0"), ReplicationSide::Source, m.id)
            .await
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::Internal, "{err:?}");
        let debug = format!("{err:?}");
        assert!(
            debug.contains("drop the slots: database error 42501"),
            "{debug}"
        );
        let admin = replicator(&source.url, &destination.url, None, true);
        admin
            .teardown(&s("s0"), ReplicationSide::Source, m.id)
            .await
            .unwrap();
        assert_eq!(objects(&admin, "s0").await, []);
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
        exec(&pair.publisher, &format!("DROP ROLE IF EXISTS {limited}")).await;
    })
    .await;
}

/// Task 2.4 (L10, L12, L13): the probe passes on a prepared pair and names each prerequisite
/// taken away.
#[tokio::test]
async fn the_probe_names_each_missing_prerequisite() {
    let test = "the_probe_names_each_missing_prerequisite";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let mover = format!("lm_mover_{}", std::process::id());
    let body = async {
        replication_role(&pair.publisher, &source).await;
        let url = Some(pair.replication_url(&source.name));
        let r = replicator(&source.url, &destination.url, url.clone(), true);
        let report = r.probe(&s("s0"), &s("s1")).await.unwrap();
        assert!(report.ready(), "{}", report.describe_missing());
        // L10: the source's WAL rate (a busy server writes some) and its 1 GB slot limit.
        let wal = report
            .source_wal
            .expect("the probe measures the source's WAL");
        assert!(wal.bytes_per_second > 0, "{wal:?}");
        assert_eq!(wal.keep_bytes, Some(1024 * 1024 * 1024));
        for (shard, db) in [("s0", &source), ("s1", &destination)] {
            let version: String = scalar(&db.url, "SHOW server_version").await;
            let check = report
                .checks
                .iter()
                .find(|c| c.item == Prerequisite::ServerVersion && c.shard == s(shard));
            assert_eq!(check.unwrap().found, version);
        }
        probe_wal_retention(&r, &pair.publisher).await;
        probe_free_slots(&r, &pair).await;
        probe_senders_and_workers(&r, &pair).await;
        probe_role_and_grants(&r, &pair.publisher, &source).await;
        probe_replication_url(&source, &destination, url).await;
        probe_destination_privileges(&pair, &source, &destination, &mover).await;
    };
    finally(body, async {
        keep_wal(&pair.publisher, "1GB").await;
        sync_workers(&pair.subscriber, None).await;
        drop_held_slots(&pair.publisher).await;
        exec(
            &pair.publisher,
            &format!("ALTER ROLE {ROLE} LOGIN REPLICATION"),
        )
        .await;
        source.remove().await;
        destination.remove().await;
        exec(&pair.subscriber, &format!("DROP ROLE IF EXISTS {mover}")).await;
    })
    .await;
}

/// Sets the publisher's `max_slot_wal_keep_size` (`ALTER SYSTEM` runs outside a transaction,
/// so in a statement of its own).
async fn keep_wal(admin: &str, setting: &str) {
    let sql = format!("ALTER SYSTEM SET max_slot_wal_keep_size = '{setting}'");
    exec(admin, &sql).await;
    exec(admin, "SELECT pg_reload_conf()").await;
}

/// The probe's finding for `item` on `shard`, once its verdict is `ok` (settings reload in
/// the background, so the probe is repeated for a while), with the report.
async fn finding(
    r: &PgTenantReplicator,
    shard: &str,
    item: Prerequisite,
    ok: bool,
) -> (String, ProbeReport) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let report = r.probe(&s("s0"), &s("s1")).await.unwrap();
        let check = report
            .checks
            .iter()
            .find(|c| c.item == item && c.shard == s(shard))
            .unwrap()
            .clone();
        if check.ok == ok {
            return (check.found, report);
        }
        assert!(Instant::now() < deadline, "{shard}: {item} stays {check:?}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Unbounded and zero WAL retention are both refused (L10).
async fn probe_wal_retention(r: &PgTenantReplicator, publisher: &str) {
    for (setting, found) in [("-1", "-1 (unbounded)"), ("0", "0 (keeps no WAL)")] {
        keep_wal(publisher, setting).await;
        let (got, report) = finding(r, "s0", Prerequisite::WalRetention, false).await;
        assert_eq!(got, found);
        let missing = report.describe_missing();
        assert_eq!(missing, format!("s0: max_slot_wal_keep_size ({found})"));
    }
    keep_wal(publisher, "1GB").await;
    finding(r, "s0", Prerequisite::WalRetention, true).await;
}

/// The physical slots [`probe_free_slots`] holds on the publisher.
const HELD_SLOTS: &str = "lm\\_held\\_%";

async fn drop_held_slots(publisher: &str) {
    let sql = format!(
        "SELECT count(pg_drop_replication_slot(slot_name)) FROM pg_replication_slots
         WHERE slot_name LIKE '{HELD_SLOTS}'"
    );
    scalar::<i64>(publisher, &sql).await;
}

/// Sets the subscriber's `max_sync_workers_per_subscription` (`None`: the default) and
/// reloads.
async fn sync_workers(subscriber: &str, workers: Option<u32>) {
    let sql = workers.map_or_else(
        || "ALTER SYSTEM RESET max_sync_workers_per_subscription".to_owned(),
        |n| format!("ALTER SYSTEM SET max_sync_workers_per_subscription = {n}"),
    );
    exec(subscriber, &sql).await;
    exec(subscriber, "SELECT pg_reload_conf()").await;
}

/// The slots and walsenders a move needs (1 + the destination's sync workers) and what the
/// servers have free, as the probe must count them.
async fn capacity(pair: &Pair) -> (i64, i64, i64, i64) {
    let needed: i64 = scalar(
        &pair.subscriber,
        "SELECT 1 + current_setting('max_sync_workers_per_subscription')::bigint",
    )
    .await;
    let free_slots: i64 = scalar(
        &pair.publisher,
        "SELECT current_setting('max_replication_slots')::bigint
                - (SELECT count(*) FROM pg_replication_slots)",
    )
    .await;
    let free_senders: i64 = scalar(
        &pair.publisher,
        "SELECT current_setting('max_wal_senders')::bigint
                - (SELECT count(*) FROM pg_stat_replication)",
    )
    .await;
    let free_workers: i64 = scalar(
        &pair.subscriber,
        "SELECT current_setting('max_logical_replication_workers')::bigint
                - (SELECT count(*) FROM pg_stat_subscription WHERE pid IS NOT NULL)",
    )
    .await;
    (needed, free_slots, free_senders, free_workers)
}

/// Physical slots taken until one fewer than a move needs is free: `max_replication_slots`
/// fails, naming the counts.
async fn probe_free_slots(r: &PgTenantReplicator, pair: &Pair) {
    let (needed, free, _, _) = capacity(pair).await;
    let hold = free - needed + 1;
    assert!(hold > 0, "{free} free slots, {needed} needed");
    for i in 0..hold {
        let sql = format!("SELECT pg_create_physical_replication_slot('lm_held_{i}')::text");
        scalar::<String>(&pair.publisher, &sql).await;
    }
    let (found, report) = finding(r, "s0", Prerequisite::ReplicationSlots, false).await;
    assert_eq!(found, format!("{} free, {needed} needed", needed - 1));
    let missing = report.describe_missing();
    assert_eq!(missing, format!("s0: max_replication_slots ({found})"));
    drop_held_slots(&pair.publisher).await;
    finding(r, "s0", Prerequisite::ReplicationSlots, true).await;
}

/// More sync workers per subscription than the servers can serve: walsenders on the source
/// and apply workers on the destination fail, naming the counts.
async fn probe_senders_and_workers(r: &PgTenantReplicator, pair: &Pair) {
    let (_, _, free_senders, free_workers) = capacity(pair).await;
    let workers = u32::try_from(free_senders.max(free_workers)).unwrap();
    sync_workers(&pair.subscriber, Some(workers)).await;
    let needed = i64::from(workers) + 1;
    let (senders, _) = finding(r, "s0", Prerequisite::WalSenders, false).await;
    assert_eq!(senders, format!("{free_senders} free, {needed} needed"));
    let (apply, _) = finding(r, "s1", Prerequisite::ApplyWorkers, false).await;
    assert_eq!(apply, format!("{free_workers} free, {needed} needed"));
    sync_workers(&pair.subscriber, None).await;
    finding(r, "s0", Prerequisite::WalSenders, true).await;
    finding(r, "s1", Prerequisite::ApplyWorkers, true).await;
}

/// The replication role must replicate, and read every published table (L12).
async fn probe_role_and_grants(r: &PgTenantReplicator, publisher: &str, source: &Shard) {
    exec(publisher, &format!("ALTER ROLE {ROLE} NOREPLICATION")).await;
    let (found, _) = finding(r, "s0", Prerequisite::ReplicationRole, false).await;
    assert_eq!(found, "LOGIN NOREPLICATION");
    exec(publisher, &format!("ALTER ROLE {ROLE} REPLICATION")).await;
    exec(&source.url, &format!("REVOKE SELECT ON nodes FROM {ROLE}")).await;
    let (found, _) = finding(r, "s0", Prerequisite::ReplicationGrants, false).await;
    assert_eq!(found, "1 of 66 tables not readable");
    replication_role(publisher, source).await;
    finding(r, "s0", Prerequisite::ReplicationGrants, true).await;
}

/// The source's replication URL must be configured and verify the server (L12).
async fn probe_replication_url(source: &Shard, destination: &Shard, url: Option<String>) {
    let unset = replicator(&source.url, &destination.url, None, true);
    let report = unset.probe(&s("s0"), &s("s1")).await.unwrap();
    assert_eq!(
        report.describe_missing(),
        "s0: replication_url (not configured); s0: sslmode (no replication_url)"
    );
    let strict = replicator(&source.url, &destination.url, url, false);
    let report = strict.probe(&s("s0"), &s("s1")).await.unwrap();
    assert_eq!(report.describe_missing(), "s0: sslmode (sslmode=disable)");
}

/// A destination connection that may not create subscriptions or read replication origins
/// (L12), then one that may.
async fn probe_destination_privileges(
    pair: &Pair,
    source: &Shard,
    destination: &Shard,
    mover: &str,
) {
    let role = format!("CREATE ROLE {mover} LOGIN PASSWORD '{mover}'");
    exec(&pair.subscriber, &role).await;
    let (scheme, rest) = destination.url.split_once("://").unwrap();
    let (_, host) = rest.rsplit_once('@').unwrap();
    let as_mover = format!("{scheme}://{mover}:{mover}@{host}");
    let url = Some(pair.replication_url(&source.name));
    let limited = replicator(&source.url, &as_mover, url, true);
    let (found, _) = finding(&limited, "s1", Prerequisite::CreateSubscription, false).await;
    assert_eq!(
        found,
        "missing pg_create_subscription, CREATE on the database, \
         EXECUTE on pg_replication_origin_progress"
    );
    let grants = [
        "pg_create_subscription TO {mover}".to_owned(),
        format!("CREATE ON DATABASE {} TO {{mover}}", destination.name),
        "EXECUTE ON FUNCTION pg_replication_origin_progress(text, boolean) TO {mover}".to_owned(),
    ];
    for grant in &grants {
        let grant = grant.replace("{mover}", mover);
        exec(&destination.url, &format!("GRANT {grant}")).await;
    }
    let (found, _) = finding(&limited, "s1", Prerequisite::CreateSubscription, true).await;
    assert_eq!(found, "granted");
    for grant in &grants {
        let revoke = grant.replace(" TO {mover}", &format!(" FROM {mover}"));
        exec(&destination.url, &format!("REVOKE {revoke}")).await;
    }
}

// ---------------------------------------------------------------------------------------------
// A table sync stopped by a worker error (task 8.4, L10).
// ---------------------------------------------------------------------------------------------

/// Task 8.4 (L10): a table-sync worker whose table is in `init` while its slot is already on
/// the source (what a subscriber crash leaves when it loses the asynchronously committed
/// `data` state of a worker that had created its slot) fails creating the slot, and
/// `disable_on_error` stops the sync. `enable` drops the stale slot first, so the copy starts
/// over and every table becomes `ready`.
#[tokio::test]
async fn a_sync_stopped_by_a_stale_table_sync_slot_completes_after_enable() {
    let test = "a_sync_stopped_by_a_stale_table_sync_slot_completes_after_enable";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        let (r, m) = seeded(&pair, &source, &destination).await;
        let slot = disabled_with_a_stale_slot(&r, &m, &source, &destination).await;
        // Enabled as `start` does, without dropping the slot: the worker fails on it.
        r.start(&m).await.unwrap();
        let stopped = wait_stopped(&r, &m).await;
        assert!(stopped.sync_errors >= 1, "{stopped:?}");

        r.enable(&m).await.unwrap();
        let ready = wait_ready_after(&r, &m, &stopped).await;
        assert_eq!(ready.sync_errors, stopped.sync_errors, "no new sync error");
        assert_eq!(slot_count(&pair, &slot).await, 0, "{slot}");
        assert_same_rows(&source, &destination, m.tenant).await;
        teardown_both(&r, &m).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// Task 8.4 (L10): `enable` drops the stale table-sync slot of a table still in `init` before
/// any worker meets it, so the sync never stops on it.
#[tokio::test]
async fn enable_drops_the_stale_table_sync_slot_of_an_unfinished_table_first() {
    let test = "enable_drops_the_stale_table_sync_slot_of_an_unfinished_table_first";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        let (r, m) = seeded(&pair, &source, &destination).await;
        let slot = disabled_with_a_stale_slot(&r, &m, &source, &destination).await;

        r.enable(&m).await.unwrap();

        assert_eq!(slot_count(&pair, &slot).await, 0, "{slot}");
        wait_ready(&r, &m).await;
        assert_eq!(r.progress(&m).await.unwrap().sync_errors, 0);
        assert_same_rows(&source, &destination, m.tenant).await;
        teardown_both(&r, &m).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// `enable` while a table still copies (L10): another table's error disables the subscription,
/// but a worker in the middle of its copy only sees that afterwards. Its slot, idle during the
/// copy, must stay, or the copied table could never resume (`finished` without a slot).
#[tokio::test]
async fn enable_keeps_the_table_sync_slot_of_a_copy_still_running() {
    let test = "enable_keeps_the_table_sync_slot_of_a_copy_still_running";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        let (r, m) = seeded(&pair, &source, &destination).await;
        slow_groups_copy(&source, &destination).await;
        let oid = r.start(&m).await.unwrap().subscription_oid;
        wait_sync_slot(&pair.publisher, &source, &destination, oid).await;
        // As `disable_on_error` does for another table's failed worker.
        let disable = format!("ALTER SUBSCRIPTION {} DISABLE", m.name());
        exec(&destination.url, &disable).await;

        r.enable(&m).await.unwrap();

        let groups: i64 = scalar(&destination.url, "SELECT 'groups'::regclass::oid::bigint").await;
        let slot = format!(
            "SELECT count(*) FROM pg_replication_slots
             WHERE database = '{}' AND slot_name LIKE 'pg\\_{oid}\\_sync\\_{groups}\\_%'",
            source.name
        );
        assert_eq!(scalar::<i64>(&pair.publisher, &slot).await, 1, "slot kept");
        wait_ready(&r, &m).await;
        assert_eq!(r.progress(&m).await.unwrap().sync_errors, 0);
        assert_same_rows(&source, &destination, m.tenant).await;
        teardown_both(&r, &m).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// `m`'s subscription created but left disabled (a `start` stopped before enabling it, so
/// every table is `init`), with a stale table-sync slot of `groups` on the source; its name.
async fn disabled_with_a_stale_slot(
    r: &PgTenantReplicator,
    m: &ReplicatedMove,
    source: &Shard,
    destination: &Shard,
) -> String {
    exec(
        &source.url,
        "CREATE FUNCTION lm_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN RAISE EXCEPTION 'the mover stops here'; END $$;
         CREATE TRIGGER lm_refuse BEFORE UPDATE OF subscription_oid ON move_replication
             FOR EACH ROW EXECUTE FUNCTION lm_refuse()",
    )
    .await;
    r.start(m).await.unwrap_err();
    exec(&source.url, "DROP TRIGGER lm_refuse ON move_replication").await;
    stale_sync_slot(source, destination, m).await
}

/// Slots named `slot` on the publisher server.
async fn slot_count(pair: &Pair, slot: &str) -> i64 {
    let sql = format!("SELECT count(*) FROM pg_replication_slots WHERE slot_name = '{slot}'");
    scalar(&pair.publisher, &sql).await
}

/// Creates on the source the table-sync slot of `groups` for `m`'s subscription, as a worker
/// does before copying: `pg_<suboid>_sync_<relid>_<subscriber system identifier>`.
async fn stale_sync_slot(source: &Shard, destination: &Shard, m: &ReplicatedMove) -> String {
    let name = scalar::<String>(
        &destination.url,
        &format!(
            "SELECT format('pg_%s_sync_%s_%s', s.oid, 'groups'::regclass::oid,
                           (SELECT system_identifier FROM pg_control_system()))
             FROM pg_subscription s WHERE s.subname = '{}'",
            m.name()
        ),
    )
    .await;
    let create = format!("SELECT pg_create_logical_replication_slot('{name}', 'pgoutput')::text");
    let _: String = scalar(&source.url, &create).await;
    name
}

/// Task 8.4 (L10): the subscriber crashes mid-sync (an immediate shutdown, crash recovery at
/// its start) and comes back. The sync completes, the subscription enabled again whenever a
/// worker error stopped it (as `syncing` does, within its restarts), and the tenant's rows
/// arrive whole.
///
/// Rarely the crash falls between the drop of a table's slot on the source and its recorded
/// `ready`: the table then stays `finished` without a slot, which nothing on the server repairs.
/// The mover aborts such a move (`slotless`); here the sync counts as over once the state has
/// lasted, and the teardown must still leave nothing.
#[tokio::test]
async fn a_subscriber_crash_mid_sync_completes_with_bounded_restarts() {
    let test = "a_subscriber_crash_mid_sync_completes_with_bounded_restarts";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let Some(subscriber_ctl) = var(SUBSCRIBER_CTL) else {
        skip(test, SUBSCRIBER_CTL);
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        let (r, m) = seeded(&pair, &source, &destination).await;
        slow_groups_copy(&source, &destination).await;
        let oid = r.start(&m).await.unwrap().subscription_oid;
        wait_sync_slot(&pair.publisher, &source, &destination, oid).await;
        assert!(control(&subscriber_ctl, "crash").await);
        assert!(control(&subscriber_ctl, "start").await);
        exec(&destination.url, "DROP TRIGGER lm_slow ON groups").await;
        let deadline = Instant::now() + WAIT;
        let (mut restarts, mut slotless) = (0, None);
        let whole = loop {
            let p = r.progress(&m).await.unwrap();
            assert_eq!((p.apply_errors, p.slot_lost), (0, false), "{p:?}");
            if p.all_ready() {
                break true;
            }
            if !p.enabled || p.copied_without_slot().is_empty() {
                slotless = None;
            } else if slotless.get_or_insert_with(Instant::now).elapsed() > SLOTLESS {
                break false;
            }
            if !p.enabled {
                restarts += 1;
                assert!(restarts <= 5, "the sync keeps stopping: {p:?}");
                r.enable(&m).await.unwrap();
            }
            assert!(Instant::now() < deadline, "tables not ready: {p:?}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        if whole {
            assert_same_rows(&source, &destination, m.tenant).await;
        }
        teardown_both(&r, &m).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        control(&subscriber_ctl, "start").await;
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// Tenant X seeded on `source`, the replication role, and the replicator and move of X.
async fn seeded(
    pair: &Pair,
    source: &Shard,
    destination: &Shard,
) -> (PgTenantReplicator, ReplicatedMove) {
    seed(&source.db, tenant(X), 3).await;
    replication_role(&pair.publisher, source).await;
    let r = replicator(
        &source.url,
        &destination.url,
        Some(pair.replication_url(&source.name)),
        true,
    );
    (r, replicated(tenant(X)))
}

/// Waits until a worker error disabled the subscription, tables not ready and no apply error:
/// a stopped sync.
async fn wait_stopped(r: &PgTenantReplicator, m: &ReplicatedMove) -> ReplicationProgress {
    let deadline = Instant::now() + WAIT;
    loop {
        let p = r.progress(m).await.unwrap();
        // PostgreSQL commits the disable before the stopped worker's error reaches the
        // statistics: wait for both.
        if !p.enabled && p.sync_errors >= 1 {
            assert!(!p.all_ready() && p.apply_errors == 0, "{p:?}");
            return p;
        }
        assert!(Instant::now() < deadline, "the sync never stopped: {p:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// [`wait_ready`] with the sync errors of `stopped` retried: only errors beyond them fail.
async fn wait_ready_after(
    r: &PgTenantReplicator,
    m: &ReplicatedMove,
    stopped: &ReplicationProgress,
) -> ReplicationProgress {
    let deadline = Instant::now() + WAIT;
    loop {
        let p = r.progress(m).await.unwrap();
        let counted = ReplicationProgress {
            sync_errors: p.sync_errors.saturating_sub(stopped.sync_errors),
            ..p.clone()
        };
        assert_eq!(counted.failure(), None, "{p:?}");
        assert!(p.enabled, "stopped again: {p:?}");
        if p.all_ready() {
            return p;
        }
        assert!(
            Instant::now() < deadline,
            "tables not ready: {:?}",
            p.tables
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// The destination holds exactly the source's rows of `tenant` in every published table.
async fn assert_same_rows(source: &Shard, destination: &Shard, tenant: TenantId) {
    for (table, key) in published_tables() {
        assert_eq!(
            digest(&source.url, table, key, tenant).await,
            digest(&destination.url, table, key, tenant).await,
            "{table}"
        );
    }
}

/// Review of task 8.4: `enable` names the stale table-sync slots exactly, the subscriber's
/// system identifier included, so a slot with the same subscription and relation OIDs from
/// another subscriber (another move from the same source into a destination built from the
/// same migrations) is left alone, and `progress` does not report it.
#[tokio::test]
async fn enable_leaves_another_subscribers_slot_with_the_same_oids_alone() {
    let test = "enable_leaves_another_subscribers_slot_with_the_same_oids_alone";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        let (r, m) = seeded(&pair, &source, &destination).await;
        let slot = disabled_with_a_stale_slot(&r, &m, &source, &destination).await;
        let (prefix, sysid) = slot.rsplit_once('_').unwrap();
        let other = format!("{prefix}_{}", sysid.parse::<u64>().unwrap() + 1);
        let create =
            format!("SELECT pg_create_logical_replication_slot('{other}', 'pgoutput')::text");
        let _: String = scalar(&source.url, &create).await;
        let before = r.progress(&m).await.unwrap();
        let groups = before.tables.iter().find(|t| t.table == "groups").unwrap();
        assert_eq!(groups.slot, SyncSlot::Idle, "{before:?}");

        r.enable(&m).await.unwrap();

        assert_eq!(slot_count(&pair, &slot).await, 0, "{slot}");
        assert_eq!(slot_count(&pair, &other).await, 1, "{other}");
        wait_ready(&r, &m).await;
        let drop = format!("SELECT pg_drop_replication_slot('{other}')::text");
        let _: String = scalar(&source.url, &drop).await;
        teardown_both(&r, &m).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// Review of task 8.4: a subscriber lost without a TCP reset leaves the stopped worker's
/// walsender holding its table-sync slot until `wal_sender_timeout`. `progress` reports the
/// slot held, and `enable` terminates the walsender and drops the slot, so the sync
/// completes. A decoy subscription on an empty publication holds the slot here.
#[tokio::test]
async fn enable_releases_a_stale_sync_slot_a_walsender_still_holds() {
    let test = "enable_releases_a_stale_sync_slot_a_walsender_still_holds";
    let Some(pair) = Pair::or_skip(test) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let source = Shard::new(&pair.publisher).await;
    let destination = Shard::new(&pair.subscriber).await;
    let body = async {
        let (r, m) = seeded(&pair, &source, &destination).await;
        let slot = disabled_with_a_stale_slot(&r, &m, &source, &destination).await;
        exec(&source.url, "CREATE PUBLICATION lm_decoy").await;
        let decoy = format!(
            "CREATE SUBSCRIPTION lm_decoy CONNECTION '{}' PUBLICATION lm_decoy
             WITH (create_slot = false, slot_name = '{slot}', copy_data = false)",
            pair.replication_url(&source.name)
        );
        exec(&destination.url, &decoy).await;
        let held = wait_held(&r, &m).await;
        assert!(!held.enabled, "{held:?}");

        r.enable(&m).await.unwrap();

        assert_eq!(slot_count(&pair, &slot).await, 0, "{slot}");
        wait_ready(&r, &m).await;
        for sql in [
            "ALTER SUBSCRIPTION lm_decoy DISABLE",
            "ALTER SUBSCRIPTION lm_decoy SET (slot_name = NONE)",
            "DROP SUBSCRIPTION lm_decoy",
        ] {
            exec(&destination.url, sql).await;
        }
        exec(&source.url, "DROP PUBLICATION lm_decoy").await;
        assert_same_rows(&source, &destination, m.tenant).await;
        teardown_both(&r, &m).await;
        assert_nothing_left(&r).await;
    };
    finally(body, async {
        source.remove().await;
        destination.remove().await;
    })
    .await;
}

/// Waits until `progress` reports a table-sync slot of `m` held by a walsender.
async fn wait_held(r: &PgTenantReplicator, m: &ReplicatedMove) -> ReplicationProgress {
    let deadline = Instant::now() + WAIT;
    loop {
        let p = r.progress(m).await.unwrap();
        if p.sync_slot_held() {
            return p;
        }
        assert!(Instant::now() < deadline, "the slot was never held: {p:?}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}
