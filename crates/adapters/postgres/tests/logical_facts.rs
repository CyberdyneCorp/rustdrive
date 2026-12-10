//! The PostgreSQL logical-replication behaviours the online tenant move relies on (phase 9,
//! task 1.1; `openspec/changes/phase-9-online-tenant-move`, decisions L1–L11). Plain SQL in
//! scratch databases on two servers, no Rustdrive migration.
//!
//! `scripts/pg_logical_pair.sh up` starts the servers and `scripts/pg_logical_pair.sh env` prints
//! the variables:
//! - `RUSTDRIVE_LOGICAL_PUBLISHER_URL`, `RUSTDRIVE_LOGICAL_SUBSCRIBER_URL`: superuser logins on
//!   the two servers (`wal_level = logical`);
//! - `RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO`: the publisher as the subscriber server reaches it,
//!   in `key=value` form without `dbname`;
//! - `RUSTDRIVE_LOGICAL_PUBLISHER_CTL`: a command that stops (`<command> stop`) and starts
//!   (`<command> start`) the publisher, for the teardown fact only.
//!
//! Each test skips when its variables are unset. The tests share the servers and change
//! server-wide state (a stopped publisher, a lowered `max_slot_wal_keep_size`), so they run one
//! at a time; each drops the subscriptions, slots and databases it creates.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::future::Future;
use std::panic::{AssertUnwindSafe, resume_unwind};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use futures::FutureExt;
use sqlx::{AssertSqlSafe, Connection, PgConnection};

const PUBLISHER_URL: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_URL";
const SUBSCRIBER_URL: &str = "RUSTDRIVE_LOGICAL_SUBSCRIBER_URL";
const PUBLISHER_CONNINFO: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_CONNINFO";
const PUBLISHER_CTL: &str = "RUSTDRIVE_LOGICAL_PUBLISHER_CTL";

/// How long a replication step may take before the test fails.
const WAIT: Duration = Duration::from_secs(60);

/// A two-tenant table, created alike on both servers.
const ITEMS: &str = "CREATE SCHEMA f;
    CREATE TABLE f.items (
        tenant_id text NOT NULL,
        id integer NOT NULL,
        body text,
        PRIMARY KEY (tenant_id, id)
    )";

/// Rows of tenants `x` (three) and `y` (two).
const TWO_TENANTS: &str = "INSERT INTO f.items VALUES
    ('x', 1, 'a'), ('x', 2, 'b'), ('x', 3, 'c'), ('y', 1, 'd'), ('y', 2, 'e')";

/// Rows per tenant of `f.items` below `id` 100 (the markers), as `x:3,y:2`.
const TENANTS: &str =
    "SELECT coalesce(string_agg(tenant_id || ':' || n, ',' ORDER BY tenant_id), '')
    FROM (SELECT tenant_id, count(*) AS n FROM f.items WHERE id < 100 GROUP BY tenant_id) AS t";

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

#[derive(Debug, Clone)]
struct Pair {
    publisher_url: String,
    subscriber_url: String,
    conninfo: String,
}

impl Pair {
    fn from_env() -> Option<Self> {
        let pair = Self {
            publisher_url: var(PUBLISHER_URL)?,
            subscriber_url: var(SUBSCRIBER_URL)?,
            conninfo: var(PUBLISHER_CONNINFO)?,
        };
        Some(pair)
    }

    fn or_skip(test: &str) -> Option<Self> {
        let pair = Self::from_env();
        if pair.is_none() {
            skip(
                test,
                &format!("{PUBLISHER_URL}, {SUBSCRIBER_URL} and {PUBLISHER_CONNINFO} are"),
            );
        }
        pair
    }
}

/// A `skipping` line, which `scripts/run_named_tests.sh` turns into a failure.
fn skip(test: &str, unset: &str) {
    eprintln!("skipping {test}: {unset} not set (scripts/pg_logical_pair.sh env)");
}

/// `url` with its database name replaced.
fn with_database(url: &str, name: &str) -> String {
    let (base, _) = url.rsplit_once('/').unwrap();
    format!("{base}/{name}")
}

/// A unique name of lowercase letters, digits and underscores, safe to interpolate into SQL.
fn unique() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!(
        "lf_{}_{}_{}",
        std::process::id(),
        nanos % 1_000_000_000,
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

async fn try_exec(conn: &mut PgConnection, sql: &str) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(AssertSqlSafe(sql)).execute(conn).await?;
    Ok(())
}

/// Runs `sql`, which may hold several statements (run as one implicit transaction).
async fn exec(conn: &mut PgConnection, sql: &str) {
    if let Err(err) = try_exec(conn, sql).await {
        panic!("{sql}: {err}");
    }
}

async fn text(conn: &mut PgConnection, sql: &str) -> String {
    sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_one(conn)
        .await
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
}

async fn truth(conn: &mut PgConnection, sql: &str) -> bool {
    sqlx::query_scalar(AssertSqlSafe(sql))
        .fetch_one(conn)
        .await
        .unwrap_or_else(|err| panic!("{sql}: {err}"))
}

/// Polls `sql` (a boolean) until it is true; fails after [`WAIT`].
async fn wait_for(conn: &mut PgConnection, sql: &str) {
    let deadline = Instant::now() + WAIT;
    while !truth(conn, sql).await {
        assert!(Instant::now() < deadline, "timed out waiting for: {sql}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Runs `body`, then `after` even when `body` panics.
async fn finally<T>(body: impl Future<Output = T>, after: impl Future<Output = ()>) -> T {
    let outcome = AssertUnwindSafe(body).catch_unwind().await;
    after.await;
    outcome.unwrap_or_else(|panic| resume_unwind(panic))
}

/// A scratch database of the same name on both servers, with a connection to each. The
/// subscription and its slot are named after the database too.
struct Scratch {
    pair: Pair,
    db: String,
    publisher: PgConnection,
    subscriber: PgConnection,
}

impl Scratch {
    async fn new(pair: &Pair) -> Self {
        let db = unique();
        for url in [&pair.publisher_url, &pair.subscriber_url] {
            let mut admin = PgConnection::connect(url).await.unwrap();
            exec(&mut admin, &format!("CREATE DATABASE {db}")).await;
        }
        Self {
            publisher: PgConnection::connect(&with_database(&pair.publisher_url, &db))
                .await
                .unwrap(),
            subscriber: PgConnection::connect(&with_database(&pair.subscriber_url, &db))
                .await
                .unwrap(),
            pair: pair.clone(),
            db,
        }
    }

    async fn on_both(&mut self, sql: &str) {
        exec(&mut self.publisher, sql).await;
        exec(&mut self.subscriber, sql).await;
    }

    async fn reconnect_publisher(&mut self) {
        let url = with_database(&self.pair.publisher_url, &self.db);
        self.publisher = PgConnection::connect(&url).await.unwrap();
    }

    /// Subscribes to publication `p` with `options` and returns the subscription's OID.
    async fn subscribe(&mut self, options: &str) -> u32 {
        let (db, conninfo) = (&self.db, &self.pair.conninfo);
        let with = if options.is_empty() {
            String::new()
        } else {
            format!(" WITH ({options})")
        };
        let sql = format!(
            "CREATE SUBSCRIPTION {db} CONNECTION '{conninfo} dbname={db}' PUBLICATION p{with}"
        );
        exec(&mut self.subscriber, &sql).await;
        let oid = text(
            &mut self.subscriber,
            &format!("SELECT oid::text FROM pg_subscription WHERE subname = '{db}'"),
        )
        .await;
        oid.parse().unwrap()
    }

    /// Waits until every table of the subscription is synchronized (`r`).
    async fn wait_synced(&mut self) {
        wait_for(
            &mut self.subscriber,
            "SELECT count(*) > 0 AND bool_and(srsubstate = 'r') FROM pg_subscription_rel",
        )
        .await;
    }

    /// Tears the subscription down without the publisher (decision L11), then drops its slots
    /// on the publisher and both databases.
    async fn finish(self) {
        let Self {
            pair,
            db,
            publisher,
            mut subscriber,
        } = self;
        drop(publisher);
        let exists = format!("SELECT count(*) = 1 FROM pg_subscription WHERE subname = '{db}'");
        if truth(&mut subscriber, &exists).await {
            exec(&mut subscriber, &format!("ALTER SUBSCRIPTION {db} DISABLE")).await;
            let detach = format!("ALTER SUBSCRIPTION {db} SET (slot_name = NONE)");
            exec(&mut subscriber, &detach).await;
            exec(&mut subscriber, &format!("DROP SUBSCRIPTION {db}")).await;
        }
        drop(subscriber);
        let mut admin = PgConnection::connect(&pair.publisher_url).await.unwrap();
        drop_slots(&mut admin, &format!("database = '{db}'")).await;
        exec(&mut admin, &format!("DROP DATABASE {db} WITH (FORCE)")).await;
        let mut admin = PgConnection::connect(&pair.subscriber_url).await.unwrap();
        exec(&mut admin, &format!("DROP DATABASE {db} WITH (FORCE)")).await;
    }
}

/// Drops the publisher's slots matching `filter` (a condition on `pg_replication_slots`) after
/// terminating the walsenders holding them, as the source side of decision L11 does.
async fn drop_slots(publisher: &mut PgConnection, filter: &str) {
    let terminate = format!(
        "SELECT pg_terminate_backend(active_pid) FROM pg_replication_slots \
         WHERE active AND {filter}"
    );
    exec(publisher, &terminate).await;
    let inactive = format!(
        "SELECT bool_and(NOT active) IS NOT FALSE FROM pg_replication_slots WHERE {filter}"
    );
    wait_for(publisher, &inactive).await;
    let drop = format!(
        "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE {filter}"
    );
    exec(publisher, &drop).await;
}

/// L1, L2: a row-filtered publication copies, then streams, only the filtered tenant's rows.
#[tokio::test]
async fn a_row_filtered_publication_copies_and_streams_only_the_filtered_tenant() {
    let Some(pair) = Pair::or_skip("a_row_filtered_publication") else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut s = Scratch::new(&pair).await;
    s.on_both(ITEMS).await;
    exec(&mut s.publisher, TWO_TENANTS).await;
    let publication = "CREATE PUBLICATION p FOR TABLE f.items WHERE (tenant_id = 'x') \
                       WITH (publish = 'insert, update, delete')";
    exec(&mut s.publisher, publication).await;
    s.subscribe("copy_data = true").await;
    s.wait_synced().await;
    assert_eq!(
        text(&mut s.subscriber, TENANTS).await,
        "x:3",
        "initial copy"
    );

    let more = "INSERT INTO f.items VALUES ('y', 99, 'f'), ('x', 99, 'g')";
    exec(&mut s.publisher, more).await;
    wait_for(&mut s.subscriber, "SELECT count(*) = 4 FROM f.items").await;
    assert_eq!(
        text(&mut s.subscriber, TENANTS).await,
        "x:4",
        "streamed changes"
    );
    s.finish().await;
}

/// Publishes tenant `x` of [`TWO_TENANTS`] with `publish` (the default when `None`), and
/// checks `pg_publication.pubtruncate` as the mover reads it back (L3).
async fn publish_tenant_x(s: &mut Scratch, publish: Option<&str>) {
    s.on_both(ITEMS).await;
    exec(&mut s.publisher, TWO_TENANTS).await;
    let with = publish.map_or_else(String::new, |p| format!(" WITH (publish = '{p}')"));
    let publication =
        format!("CREATE PUBLICATION p FOR TABLE f.items WHERE (tenant_id = 'x'){with}");
    exec(&mut s.publisher, &publication).await;
    let pubtruncate = truth(&mut s.publisher, "SELECT pubtruncate FROM pg_publication").await;
    assert_eq!(pubtruncate, publish.is_none(), "pg_publication.pubtruncate");
}

/// The tenants left on the subscriber after a `TRUNCATE` on the publisher, for a publication of
/// tenant `x` with `publish` (the default when `None`). The subscriber also holds a row of
/// tenant `z` that was never published.
async fn after_truncate(pair: &Pair, publish: Option<&str>) -> String {
    let mut s = Scratch::new(pair).await;
    publish_tenant_x(&mut s, publish).await;
    exec(
        &mut s.subscriber,
        "INSERT INTO f.items VALUES ('z', 1, 'h')",
    )
    .await;
    s.subscribe("").await;
    s.wait_synced().await;
    assert_eq!(text(&mut s.subscriber, TENANTS).await, "x:3,z:1");

    // The marker row tells when the apply worker has passed the TRUNCATE.
    let truncate = "TRUNCATE f.items; INSERT INTO f.items VALUES ('x', 100, 'marker')";
    exec(&mut s.publisher, truncate).await;
    wait_for(
        &mut s.subscriber,
        "SELECT count(*) = 1 FROM f.items WHERE id = 100",
    )
    .await;
    let left = text(&mut s.subscriber, TENANTS).await;
    s.finish().await;
    left
}

/// L3: with `publish = 'insert, update, delete'` a `TRUNCATE` does not reach the subscriber;
/// with the default `publish` it empties the subscriber's whole table, ignoring the row filter
/// (tenant `z`'s row goes too).
#[tokio::test]
async fn a_truncate_reaches_the_subscriber_only_when_published_and_ignores_the_row_filter() {
    let Some(pair) = Pair::or_skip("a_truncate_reaches_the_subscriber") else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let without = after_truncate(&pair, Some("insert, update, delete")).await;
    assert_eq!(without, "x:3,z:1", "publish without truncate");
    let with = after_truncate(&pair, None).await;
    assert_eq!(with, "", "default publish");
}

/// The subscriber's side of the trigger fact: a foreign key to an empty table, a replica-only
/// trigger marking rows `moved_in` (L4's `events_mark_moved_in`) and an ordinary trigger
/// recording each row it sees in `f.fired`.
const TRIGGERED_ITEMS: &str = "CREATE SCHEMA f;
    CREATE TABLE f.parents (id integer PRIMARY KEY);
    CREATE TABLE f.items (
        tenant_id text NOT NULL,
        id integer NOT NULL,
        body text,
        parent_id integer NOT NULL REFERENCES f.parents (id),
        moved_in boolean NOT NULL DEFAULT false,
        PRIMARY KEY (tenant_id, id)
    );
    CREATE TABLE f.fired (tenant_id text, id integer);
    CREATE FUNCTION f.mark_moved_in() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN NEW.moved_in := true; RETURN NEW; END $$;
    CREATE TRIGGER mark_moved_in BEFORE INSERT OR UPDATE ON f.items
        FOR EACH ROW EXECUTE FUNCTION f.mark_moved_in();
    ALTER TABLE f.items ENABLE REPLICA TRIGGER mark_moved_in;
    CREATE FUNCTION f.record() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN INSERT INTO f.fired VALUES (NEW.tenant_id, NEW.id); RETURN NULL; END $$;
    CREATE TRIGGER ordinary AFTER INSERT OR UPDATE ON f.items
        FOR EACH ROW EXECUTE FUNCTION f.record()";

/// `moved_in` rows / all rows, then rows the ordinary trigger recorded.
const TRIGGER_STATE: &str =
    "SELECT (SELECT count(*) FILTER (WHERE moved_in) || '/' || count(*) FROM f.items)
    || ' fired:' || (SELECT count(*) FROM f.fired)";

/// L4: an `ENABLE REPLICA` trigger fires in table sync and in apply (insert and update), while
/// an ordinary trigger and a foreign-key check fire in neither. In a normal session it is the
/// other way round, which shows all three are live.
#[tokio::test]
async fn a_replica_trigger_fires_in_sync_and_apply_while_ordinary_triggers_and_foreign_keys_do_not()
{
    let Some(pair) = Pair::or_skip("a_replica_trigger_fires") else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut s = Scratch::new(&pair).await;
    let items = "CREATE SCHEMA f;
        CREATE TABLE f.items (tenant_id text NOT NULL, id integer NOT NULL, body text,
            parent_id integer NOT NULL, moved_in boolean NOT NULL DEFAULT false,
            PRIMARY KEY (tenant_id, id));
        INSERT INTO f.items (tenant_id, id, parent_id) VALUES ('x', 1, 7), ('x', 2, 7);
        CREATE PUBLICATION p FOR TABLE f.items WITH (publish = 'insert, update, delete')";
    exec(&mut s.publisher, items).await;
    exec(&mut s.subscriber, TRIGGERED_ITEMS).await;
    s.subscribe("").await;
    s.wait_synced().await;
    assert_eq!(
        text(&mut s.subscriber, TRIGGER_STATE).await,
        "2/2 fired:0",
        "table sync"
    );

    // A normal session: the ordinary trigger fires, the replica trigger does not.
    exec(
        &mut s.subscriber,
        "UPDATE f.items SET moved_in = false WHERE id = 1",
    )
    .await;
    assert_eq!(
        text(&mut s.subscriber, TRIGGER_STATE).await,
        "1/2 fired:1",
        "normal session"
    );
    exec(&mut s.subscriber, "DELETE FROM f.fired").await;

    let changes = "UPDATE f.items SET body = 'changed' WHERE id = 1;
        INSERT INTO f.items (tenant_id, id, parent_id) VALUES ('x', 3, 7)";
    exec(&mut s.publisher, changes).await;
    let applied = "SELECT count(*) = 2 FROM f.items WHERE id = 3 OR body = 'changed'";
    wait_for(&mut s.subscriber, applied).await;
    assert_eq!(
        text(&mut s.subscriber, TRIGGER_STATE).await,
        "3/3 fired:0",
        "apply"
    );
    let parents = text(&mut s.subscriber, "SELECT count(*)::text FROM f.parents").await;
    assert_eq!(parents, "0", "rows arrived without their parent");

    // A normal session checks the foreign key.
    let orphan = "INSERT INTO f.items (tenant_id, id, parent_id) VALUES ('x', 9, 7)";
    let refused = try_exec(&mut s.subscriber, orphan).await.unwrap_err();
    assert!(refused.to_string().contains("foreign key"), "{refused}");
    s.finish().await;
}

/// Runs `body` with the publisher stopped through `ctl`, and starts it again afterwards.
async fn with_publisher_stopped<T>(ctl: &str, body: impl Future<Output = T>) -> T {
    control(ctl, "stop").await;
    finally(body, control(ctl, "start")).await
}

async fn control(ctl: &str, action: &str) {
    let command = format!("{ctl} {action}");
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new("sh")
            .args(["-c", &command])
            .status()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(status.success(), "{ctl} {action}: {status}");
}

/// The publisher's stop/start command; `None` (with a `skipping` line) when it is unset.
fn ctl_or_skip(test: &str) -> Option<String> {
    let ctl = var(PUBLISHER_CTL);
    if ctl.is_none() {
        skip(test, &format!("{PUBLISHER_CTL} is"));
    }
    ctl
}

/// The destination side of decision L11's teardown, which works with the publisher down.
async fn drop_detached(subscriber: &mut PgConnection, db: &str) {
    exec(subscriber, &format!("ALTER SUBSCRIPTION {db} DISABLE")).await;
    let detach = format!("ALTER SUBSCRIPTION {db} SET (slot_name = NONE)");
    exec(subscriber, &detach).await;
    exec(subscriber, &format!("DROP SUBSCRIPTION {db}")).await;
}

/// L11: with the publisher down, `DROP SUBSCRIPTION` fails (it would drop the slot there); after
/// `SET (slot_name = NONE)` it succeeds, the slot stays on the publisher and
/// `pg_drop_replication_slot` removes it once the publisher is back.
#[tokio::test]
async fn drop_subscription_with_the_publisher_down_needs_slot_name_none_and_leaves_the_slot() {
    let test = "drop_subscription_with_the_publisher_down";
    let (Some(pair), Some(ctl)) = (Pair::or_skip(test), ctl_or_skip(test)) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut s = Scratch::new(&pair).await;
    s.on_both(ITEMS).await;
    let publication = format!("{TWO_TENANTS}; CREATE PUBLICATION p FOR TABLE f.items");
    exec(&mut s.publisher, &publication).await;
    s.subscribe("").await;
    s.wait_synced().await;

    let db = s.db.clone();
    let subscriber = &mut s.subscriber;
    let refused = with_publisher_stopped(&ctl, async {
        let drop = format!("DROP SUBSCRIPTION {db}");
        let refused = try_exec(subscriber, &drop).await.unwrap_err().to_string();
        drop_detached(subscriber, &db).await;
        refused
    })
    .await;
    assert!(refused.contains("drop replication slot"), "{refused}");

    s.reconnect_publisher().await;
    let slot = format!("SELECT count(*)::text FROM pg_replication_slots WHERE slot_name = '{db}'");
    assert_eq!(text(&mut s.publisher, &slot).await, "1", "slot left behind");
    let drop = format!("SELECT pg_drop_replication_slot('{db}')");
    exec(&mut s.publisher, &drop).await;
    assert_eq!(text(&mut s.publisher, &slot).await, "0", "slot dropped");
    s.finish().await;
}

/// Makes the subscriber's table sync slow: an `ENABLE ALWAYS` trigger sleeps 0.2 s per row, so
/// copying the 50 rows of [`SLOW_ROWS`] takes 10 s after the sync slot exists.
const SLOW_COPY: &str = "CREATE FUNCTION f.slow() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN PERFORM pg_sleep(0.2); RETURN NEW; END $$;
    CREATE TRIGGER slow BEFORE INSERT ON f.items FOR EACH ROW EXECUTE FUNCTION f.slow();
    ALTER TABLE f.items ENABLE ALWAYS TRIGGER slow";

const SLOW_ROWS: &str = "INSERT INTO f.items SELECT 'x', n, 'r' FROM generate_series(1, 50) AS n;
    CREATE PUBLICATION p FOR TABLE f.items";

/// L11: a table sync interrupted while the publisher is down (the destination torn down with
/// `slot_name = NONE`, which then skips the publisher) leaves its
/// `pg_<suboid>_sync_<relid>_<sysid>` slot there, which the source side must find by that prefix
/// and drop. (With the publisher up, `DROP SUBSCRIPTION` drops the sync slots of unfinished
/// tables itself, even with `slot_name = NONE`.)
#[tokio::test]
async fn an_interrupted_table_sync_leaves_its_sync_slot_on_the_publisher() {
    let test = "an_interrupted_table_sync";
    let (Some(pair), Some(ctl)) = (Pair::or_skip(test), ctl_or_skip(test)) else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut s = Scratch::new(&pair).await;
    s.on_both(ITEMS).await;
    exec(&mut s.publisher, SLOW_ROWS).await;
    exec(&mut s.subscriber, SLOW_COPY).await;
    let suboid = s.subscribe("").await;
    let sync_slot = format!("starts_with(slot_name, 'pg_{suboid}_sync_')");
    let has_sync_slot = format!("SELECT count(*) = 1 FROM pg_replication_slots WHERE {sync_slot}");
    let created = format!("{has_sync_slot} AND confirmed_flush_lsn IS NOT NULL");
    wait_for(&mut s.publisher, &created).await;
    let state = "SELECT string_agg(srsubstate::text, '') FROM pg_subscription_rel";
    assert_eq!(text(&mut s.subscriber, state).await, "d", "still copying");

    let db = s.db.clone();
    with_publisher_stopped(&ctl, drop_detached(&mut s.subscriber, &db)).await;

    s.reconnect_publisher().await;
    let left = truth(&mut s.publisher, &has_sync_slot).await;
    assert!(left, "sync slot left behind");
    drop_slots(&mut s.publisher, &sync_slot).await;
    let left = truth(&mut s.publisher, &has_sync_slot).await;
    assert!(!left, "sync slot dropped");
    s.finish().await;
}

/// The subscriber's origin progress has reached `lsn`.
fn origin_reached(suboid: u32, lsn: &str) -> String {
    format!(
        "SELECT coalesce(pg_replication_origin_progress('pg_{suboid}', true) >= '{lsn}', false)"
    )
}

/// L8: what the destination's origin progress says about a `pg_logical_emit_message` marker.
/// A marker alone is an empty transaction to `pgoutput` (a subscription never asks for
/// messages), so it is skipped: the source slot's `confirmed_flush_lsn` passes it, but the
/// origin progress does not reach it. A marker committed together with a published row change
/// is reached.
#[tokio::test]
async fn origin_progress_reaches_a_marker_only_with_a_published_change_in_its_transaction() {
    let Some(pair) = Pair::or_skip("origin_progress_reaches_a_marker") else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut s = Scratch::new(&pair).await;
    s.on_both(ITEMS).await;
    let publication = format!("{TWO_TENANTS}; CREATE PUBLICATION p FOR TABLE f.items");
    exec(&mut s.publisher, &publication).await;
    let suboid = s.subscribe("").await;
    s.wait_synced().await;

    let emit = "SELECT pg_logical_emit_message(true, 'rustdrive.move', 'marker')::text";
    let alone = text(&mut s.publisher, emit).await;
    let confirmed = format!(
        "SELECT confirmed_flush_lsn >= '{alone}' FROM pg_replication_slots \
         WHERE slot_name = '{}'",
        s.db
    );
    wait_for(&mut s.publisher, &confirmed).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let reached = truth(&mut s.subscriber, &origin_reached(suboid, &alone)).await;
    assert!(!reached, "a marker alone moved the origin");

    let mut tx = s.publisher.begin().await.unwrap();
    exec(&mut tx, "INSERT INTO f.items VALUES ('x', 100, 'marker')").await;
    let together = text(&mut tx, emit).await;
    tx.commit().await.unwrap();
    wait_for(&mut s.subscriber, &origin_reached(suboid, &together)).await;
    s.finish().await;
}

/// Runs `body` with the publisher's `max_slot_wal_keep_size` at `size`, then restores it.
async fn with_wal_keep_size<T>(pair: &Pair, size: &str, body: impl Future<Output = T>) -> T {
    let mut admin = PgConnection::connect(&pair.publisher_url).await.unwrap();
    let before = text(&mut admin, "SHOW max_slot_wal_keep_size").await;
    set_wal_keep_size(&mut admin, size).await;
    finally(body, async {
        set_wal_keep_size(&mut admin, &before).await;
    })
    .await
}

async fn set_wal_keep_size(admin: &mut PgConnection, size: &str) {
    let set = format!("ALTER SYSTEM SET max_slot_wal_keep_size = '{size}'");
    exec(admin, &set).await;
    exec(admin, "SELECT pg_reload_conf()").await;
    let applied = format!("SELECT current_setting('max_slot_wal_keep_size') = '{size}'");
    wait_for(admin, &applied).await;
}

/// L10: a stalled (disabled) subscriber's slot is invalidated once the publisher's WAL passes
/// `max_slot_wal_keep_size`: `wal_status` becomes `lost`.
#[tokio::test]
async fn a_stalled_subscribers_slot_past_max_slot_wal_keep_size_is_lost() {
    let Some(pair) = Pair::or_skip("a_stalled_subscribers_slot") else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let mut s = Scratch::new(&pair).await;
    s.on_both(ITEMS).await;
    let publication = format!("{TWO_TENANTS}; CREATE PUBLICATION p FOR TABLE f.items");
    exec(&mut s.publisher, &publication).await;
    s.subscribe("").await;
    s.wait_synced().await;
    let db = s.db.clone();
    exec(
        &mut s.subscriber,
        &format!("ALTER SUBSCRIPTION {db} DISABLE"),
    )
    .await;
    let status = format!("SELECT wal_status FROM pg_replication_slots WHERE slot_name = '{db}'");
    let idle = format!("SELECT NOT active FROM pg_replication_slots WHERE slot_name = '{db}'");
    wait_for(&mut s.publisher, &idle).await;

    let publisher = &mut s.publisher;
    let lost = with_wal_keep_size(&pair, "1MB", async {
        for id in 100..120 {
            if text(publisher, &status).await == "lost" {
                return true;
            }
            let wal = format!(
                "INSERT INTO f.items VALUES ('x', {id}, repeat('w', 1000)); SELECT pg_switch_wal()"
            );
            exec(publisher, &wal).await;
            exec(publisher, "CHECKPOINT").await;
        }
        false
    })
    .await;
    assert!(
        lost,
        "slot status {}",
        text(&mut s.publisher, &status).await
    );
    s.finish().await;
}
