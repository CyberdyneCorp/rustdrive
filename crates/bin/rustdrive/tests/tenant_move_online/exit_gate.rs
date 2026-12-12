//! Phase 9's exit gate on two PostgreSQL shards (tasks 9.1 and 9.4), run by
//! `.github/workflows/online-move.yml`:
//!
//! - task 9.1: four tenants, one with a row in every table a move copies on each shard
//!   (`every_kind.sql`), and one moving online from `s0` to `s1` while it and another tenant
//!   staying on `s0` write through their gates. While the move
//!   syncs, the source's publication is exactly the manifest's verbatim-copied tables plus
//!   `move_markers`, each filtered on the moving tenant (`pg_publication_tables`), with no
//!   `truncate`, column list or schema. Once it cut over, a sweep of every table with a tenant
//!   key, discovered from the database rather than the manifest, finds on each shard only
//!   tenants placed there (or departed from it), the destination's own tenant unchanged, and
//!   the moved tenant's rows in every table it had rows in on the source;
//! - task 9.4: with `s0` on a server at `wal_level = replica` (`scripts/pg_logical_pair.sh`
//!   with `PG_LOGICAL_REPLICA_PORT`: `RUSTDRIVE_LOGICAL_REPLICA_URL` and
//!   `RUSTDRIVE_LOGICAL_REPLICA_CONNINFO`) and every other prerequisite met,
//!   `shard check-replication` and `tenant move --mode online` name `wal_level` as the one
//!   missing prerequisite and change nothing, and `--mode auto` moves the tenant fenced.

use super::*;

use rustdrive_postgres::moves::manifest::{MANIFEST, Rule};

/// A tenant with a row in every table a move copies, shared with the move and isolation tests.
const EVERY_KIND: &str =
    include_str!("../../../../adapters/postgres/tests/moves_support/every_kind.sql");

/// Each table's rows per tenant: `table -> tenant -> rows`.
type TenantRows = BTreeMap<String, BTreeMap<Uuid, i64>>;

/// Creates `tenant` on `db` with a row of every kind. Its audited events wait in
/// `audit_pending` (the seed's tenant has no residency, so no audit writer chains them).
async fn every_kind(db: &Database, tenant: Uuid) {
    let sql = EVERY_KIND
        .replace("{tenant}", &tenant.to_string())
        .replace("{events}", "4");
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(db.pool())
        .await
        .unwrap();
}

/// A tenant provisioned on `s0` that keeps writing through its gate until `stop`, with no
/// audit writer of its own (the moving tenant's [`Writing`] chains the shard).
struct Staying {
    tenant: TenantId,
    stop: Arc<AtomicBool>,
    ledger: Arc<Mutex<Ledger>>,
    writer: tokio::task::JoinHandle<()>,
}

impl Staying {
    async fn start(shards: &Shards, org: &str) -> Self {
        let admin = shards.tenant(org).await;
        let parent = root(&services(&shards.s0), &admin).await;
        let (stop, ledger) = (Arc::default(), Arc::default());
        let writer = tokio::spawn(write_until(
            tenant_services(&shards.s0, admin.tenant, PlacementEpoch::FIRST),
            admin.clone(),
            parent,
            Arc::clone(&stop),
            Arc::clone(&ledger),
        ));
        Self {
            tenant: admin.tenant,
            stop,
            ledger,
            writer,
        }
    }

    async fn stop(self) -> Ledger {
        self.stop.store(true, Ordering::Release);
        self.writer.await.unwrap();
        std::mem::take(&mut *self.ledger.lock().unwrap())
    }
}

impl Shards {
    /// Records `tenant`, as `shard` holds it, placed there and active in the catalog.
    async fn place(&self, shard: &ShardId, tenant: Uuid) {
        let (org, short): (String, String) =
            sqlx::query_as("SELECT org_id, short_id FROM tenants WHERE id = $1")
                .bind(tenant)
                .fetch_one(self.pool(shard))
                .await
                .unwrap();
        sqlx::query(
            "INSERT INTO rustdrive_catalog.tenant_placements
                 (tenant_id, org_id, short_id, shard_id, state)
             VALUES ($1, $2, $3, $4, 'active')",
        )
        .bind(tenant)
        .bind(org)
        .bind(short)
        .bind(shard.as_str())
        .execute(self.s0.pool())
        .await
        .unwrap();
    }
}

/// Every base table of the shard's `public` schema with a tenant key (`tenant_id`, or `id` in
/// `tenants`), read from the database so that a table the manifest misses is swept too.
async fn tenant_keyed_tables(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT c.table_name::text, c.column_name::text
         FROM information_schema.columns c
         JOIN information_schema.tables t USING (table_schema, table_name)
         WHERE c.table_schema = 'public' AND t.table_type = 'BASE TABLE'
           AND (c.column_name = 'tenant_id' OR (c.table_name = 'tenants' AND c.column_name = 'id'))
         ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// The rows of each tenant in every tenant-keyed table of the shard.
async fn tenant_rows(pool: &PgPool) -> TenantRows {
    let mut rows = TenantRows::new();
    for (table, key) in tenant_keyed_tables(pool).await {
        let sql = format!(
            "SELECT \"{key}\"::uuid, count(*) FROM public.\"{table}\"
             WHERE \"{key}\" IS NOT NULL GROUP BY 1"
        );
        let counts: Vec<(Uuid, i64)> = sqlx::query_as(AssertSqlSafe(sql))
            .fetch_all(pool)
            .await
            .unwrap();
        rows.insert(table, counts.into_iter().collect());
    }
    rows
}

/// `table: tenant (rows)` for each table holding rows of a tenant outside `allowed`.
fn foreign_rows(rows: &TenantRows, allowed: &[Uuid]) -> Vec<String> {
    rows.iter()
        .flat_map(|(table, tenants)| {
            tenants
                .iter()
                .filter(|(tenant, _)| !allowed.contains(tenant))
                .map(move |(tenant, n)| format!("{table}: {tenant} ({n} rows)"))
        })
        .collect()
}

/// One tenant's rows per table, tables without any left out.
fn rows_of(rows: &TenantRows, tenant: Uuid) -> BTreeMap<String, i64> {
    rows.iter()
        .filter_map(|(table, tenants)| Some((table.clone(), *tenants.get(&tenant)?)))
        .collect()
}

/// What the publication of `tenant`'s move must hold, from the manifest (decisions L2, L3):
/// each verbatim-copied table filtered on its tenant key, and the markers table (L8). The
/// drained and renumbered `relationship_outbox`, `audit_pending`, the shard-local `skip` table
/// and every `none` table stay out.
fn manifest_publication(tenant: TenantId) -> BTreeMap<String, String> {
    let filter = |key: &str| format!("({key} = '{}'::uuid)", tenant.as_uuid());
    MANIFEST
        .iter()
        .filter(|e| {
            matches!(
                e.rule,
                Rule::Copy | Rule::CopyEvents | Rule::CopyAudit | Rule::CopyIdentity
            )
        })
        .map(|e| (e.table.to_owned(), filter(e.key())))
        .chain([("move_markers".to_owned(), filter("tenant_id"))])
        .collect()
}

/// What `pg_publication` and its side tables say of a publication beyond its tables.
#[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
struct PublicationShape {
    all_tables: bool,
    /// The operations published, among `insert`, `update`, `delete` and `truncate`.
    operations: Vec<String>,
    /// Schemas published whole.
    schemas: i64,
    /// Tables published with a column list.
    column_lists: i64,
}

/// The source holds one move publication, and `pg_publication_tables` lists exactly the
/// manifest's tables with the moving tenant's row filter, publishing no `truncate`.
async fn assert_publication_follows_the_manifest(pool: &PgPool, tenant: TenantId) {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT pubname::text FROM pg_publication WHERE pubname LIKE 'rd\\_move\\_%'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(names.len(), 1, "one move publication: {names:?}");
    let name = &names[0];
    let shape: PublicationShape = sqlx::query_as(
        "SELECT p.puballtables AS all_tables,
                array_remove(ARRAY[CASE WHEN p.pubinsert THEN 'insert' END,
                                   CASE WHEN p.pubupdate THEN 'update' END,
                                   CASE WHEN p.pubdelete THEN 'delete' END,
                                   CASE WHEN p.pubtruncate THEN 'truncate' END], NULL)
                  AS operations,
                (SELECT count(*) FROM pg_publication_namespace n
                 WHERE n.pnpubid = p.oid) AS schemas,
                (SELECT count(*) FROM pg_publication_rel r
                 WHERE r.prpubid = p.oid AND r.prattrs IS NOT NULL) AS column_lists
         FROM pg_publication p WHERE p.pubname = $1",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap();
    let row_changes_only = PublicationShape {
        all_tables: false,
        operations: ["insert", "update", "delete"].map(str::to_owned).to_vec(),
        schemas: 0,
        column_lists: 0,
    };
    assert_eq!(shape, row_changes_only, "{name}");
    let published: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT schemaname::text, tablename::text, rowfilter
         FROM pg_publication_tables WHERE pubname = $1",
    )
    .bind(name)
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(published.iter().all(|(schema, ..)| schema == "public"));
    let published: BTreeMap<String, String> = published
        .into_iter()
        .map(|(_, table, filter)| (table, filter.unwrap_or_else(|| "no filter".into())))
        .collect();
    assert_eq!(published, manifest_publication(tenant), "{name}");
}

/// Task 9.1: no row crosses tenants in an online move, and its publication is the manifest's.
#[tokio::test(flavor = "multi_thread")]
async fn an_online_move_brings_no_row_of_another_tenant_and_publishes_the_manifest() {
    let Some(pair) = Pair::from_env() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(isolation_scenario(&pair, &shards), shards.scrub())).await;
}

/// The tenants of the isolation scenario: A moves from `s0` to `s1` and writes; B stays on
/// `s0` and writes; C, with a row in every table a move copies, stays on `s0`, so a
/// publication letting another tenant's rows through in any of them shows on `s1`; D, the
/// same on `s1`, must come out of the move untouched.
struct Tenants {
    a: Writing,
    b: Staying,
    c: Uuid,
    d: Uuid,
}

impl Tenants {
    async fn seed(shards: &Shards) -> Self {
        let a = Writing::start(shards, "org-a").await;
        let b = Staying::start(shards, "org-b").await;
        let (c, d) = (Uuid::new_v4(), Uuid::new_v4());
        every_kind(&shards.s0, c).await;
        every_kind(&shards.s1, d).await;
        chain(&shards.s1).await;
        shards.place(&s0(), c).await;
        shards.place(&s1(), d).await;
        Self { a, b, c, d }
    }
}

async fn isolation_scenario(pair: &Pair, shards: &Shards) {
    let tenants = Tenants::seed(shards).await;
    let (a, b, c, d) = (tenants.a.tenant(), tenants.b.tenant, tenants.c, tenants.d);
    let d_before = rows_of(&tenant_rows(shards.s1.pool()).await, d);
    move_checking_the_publication(pair, shards, a).await;
    let ledger = tenants.a.stop().await;
    let stayed = tenants.b.stop().await;
    assert_moved(shards, a, &ledger, "isolation").await;
    assert!(!stayed.written.is_empty(), "B wrote during the move");
    assert!(stayed.fenced.is_empty(), "B was never fenced");

    let source = tenant_rows(shards.s0.pool()).await;
    let destination = tenant_rows(shards.s1.pool()).await;
    assert!(destination.len() >= 50, "{:?}", destination.keys());
    assert_only(&destination, &[a.as_uuid(), d], "s1");
    assert_only(&source, &[a.as_uuid(), b.as_uuid(), c], "s0");
    let d_after = rows_of(&destination, d);
    assert_eq!(d_after, d_before, "s1's own tenant untouched");
    assert_copied(&source, &destination, a);
}

/// Moves `org-a` (`tenant`) online to `s1`, checking its publication once it synced.
async fn move_checking_the_publication(pair: &Pair, shards: &Shards, tenant: TenantId) {
    let store = shards.store();
    let moves = shards.node(pair, store.clone(), quick()).await;
    let id = start(&moves, "org-a", VerifyMode::Incremental).await.id;
    drive_until(&moves, "node", id, |m| m.step >= MoveStep::CatchingUp).await;
    assert_publication_follows_the_manifest(shards.s0.pool(), tenant).await;
    let rested = finish(&moves, &store, "node", id).await;
    assert_eq!(rested.step, MoveStep::CleanupPending, "{rested:?}");
}

/// `shard` holds rows of no tenant but `allowed`.
fn assert_only(rows: &TenantRows, allowed: &[Uuid], shard: &str) {
    let foreign = foreign_rows(rows, allowed);
    assert!(
        foreign.is_empty(),
        "rows of other tenants on {shard}: {foreign:?}"
    );
}

/// The moved tenant has rows on the destination in every table the move copies in which it
/// had rows on the source.
fn assert_copied(source: &TenantRows, destination: &TenantRows, tenant: TenantId) {
    let (before, after) = (
        rows_of(source, tenant.as_uuid()),
        rows_of(destination, tenant.as_uuid()),
    );
    let missing: Vec<&str> = MANIFEST
        .iter()
        .filter(|e| e.copied() && before.contains_key(e.table))
        .filter(|e| !after.contains_key(e.table))
        .map(|e| e.table)
        .collect();
    assert!(missing.is_empty(), "not on the destination: {missing:?}");
}

/// Task 9.4: a source without `wal_level = logical` cannot move online, and `auto` moves it
/// fenced.
#[tokio::test(flavor = "multi_thread")]
async fn a_source_at_wal_level_replica_refuses_online_and_moves_fenced_under_auto() {
    let Some(pair) = replica_source() else {
        return;
    };
    let _serial = SERIAL.lock().await;
    let shards = pair.shards().await;
    Box::pin(finally(fallback_scenario(&pair, &shards), shards.scrub())).await;
}

/// The replica-level server as `s0` (the "publisher" of [`Pair`]) and the subscriber as `s1`;
/// `None` (skipped) when a variable is unset.
fn replica_source() -> Option<Pair> {
    let pair = (|| {
        Some(Pair {
            publisher_url: var("RUSTDRIVE_LOGICAL_REPLICA_URL")?,
            subscriber_url: var("RUSTDRIVE_LOGICAL_SUBSCRIBER_URL")?,
            conninfo: var("RUSTDRIVE_LOGICAL_REPLICA_CONNINFO")?,
        })
    })();
    if pair.is_none() {
        eprintln!("skipping: the RUSTDRIVE_LOGICAL_REPLICA_* variables are unset");
    }
    pair
}

/// The settings a mover needs for an online move from `s0`, which the prerequisites probe
/// checks: its replication URL, over a transport kind and CI allow.
fn online_settings(pair: &Pair, shards: &Shards) -> [(&'static str, String); 2] {
    [
        (
            "RUSTDRIVE_DATABASE__SHARDS__S0__REPLICATION_URL",
            pair.replication_url(shards.database(&s0())),
        ),
        (
            "RUSTDRIVE_MOVE__ONLINE__ALLOW_INSECURE_TRANSPORT",
            "true".to_owned(),
        ),
    ]
}

/// `org-a` on `s0` with ten folders, its audited events chained.
async fn tenant_with_folders(shards: &Shards) -> TenantId {
    let admin = shards.tenant("org-a").await;
    let source = services(&shards.s0);
    let parent = root(&source, &admin).await;
    for n in 0..10 {
        folder(&source, &admin, parent, &format!("folder {n}")).await;
    }
    chain(&shards.s0).await;
    admin.tenant
}

/// `rustdrive admin tenant move` of `org-a` to `s1` in `mode`.
fn move_in(shards: &Shards, mode: &str, extra: &[(&str, String)]) -> (bool, String) {
    let args = [
        "tenant", "move", "--org", "org-a", "--to", "s1", "--mode", mode,
    ];
    let out = shards.cli(&args, extra);
    (out.status.success(), text(&out))
}

async fn fallback_scenario(pair: &Pair, shards: &Shards) {
    let wal_level: String = sqlx::query_scalar("SELECT current_setting('wal_level')")
        .fetch_one(shards.s0.pool())
        .await
        .unwrap();
    assert_eq!(wal_level, "replica", "s0's server");
    let a = tenant_with_folders(shards).await;
    let extra = online_settings(pair, shards);
    let missing = "an online move from s0 to s1 is not possible: s0: wal_level (replica)\n";

    let out = shards.cli(&["shard", "check-replication", "s0", "s1"], &extra);
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(shown.contains(missing), "only wal_level missing: {shown}");

    let (moved, shown) = move_in(shards, "online", &extra);
    assert!(!moved && shown.contains(missing), "{shown}");
    assert_eq!(shards.placement(a).await, ("s0".into(), 1, "active".into()));

    let (moved, shown) = move_in(shards, "auto", &extra);
    assert!(moved, "{shown}");
    assert!(shown.contains("mode: fenced"), "{shown}");
    assert!(shown.contains("step: cleanup_pending"), "{shown}");
    assert_moved_fenced(shards, a).await;
}

/// The tenant is on `s1` at epoch 2 with every folder, and neither shard keeps a replication
/// object.
async fn assert_moved_fenced(shards: &Shards, tenant: TenantId) {
    assert_eq!(
        shards.placement(tenant).await,
        ("s1".into(), 2, "active".into())
    );
    let (copied, kept) = (
        shards.nodes(&s1(), tenant, None).await,
        shards.nodes(&s0(), tenant, None).await,
    );
    assert_eq!(copied, kept);
    assert_eq!(move_objects(shards.pool(&s0())).await, 0);
    assert_eq!(move_objects(shards.pool(&s1())).await, 0);
}
