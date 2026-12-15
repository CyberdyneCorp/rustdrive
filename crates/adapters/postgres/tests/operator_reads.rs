//! The operator API's reads over Postgres (tui-console K21, "Postgres" row): `CatalogAdmin`
//! as `OperatorCatalog` and `ShardAdmin` as `ShardReports` with a catalog and two shards, the
//! operator use cases over them, keyset pages, and a marker seeded into every text and JSON
//! column of every tenant table on both shards, and into the catalog fields the reads come
//! near (K14), that no answer carries.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a superuser); skipped otherwise.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod moves_support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use moves_support::{TestDb, empty_db, execute, seed, set_residency, shard, shard_db, tenant};
use rustdrive_application::fakes::{FakeClock, FakeIds};
use rustdrive_application::operator::{
    self, AnswerCache, NodeInfo, OperatorContext, OperatorServices, OperatorShard, SnapshotQuery,
};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::operator_catalog::{
    MoveListing, OperatorCatalog, PlacementFilter,
};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tenant_moves::{MoveId, MoveStore, NewMove};
use rustdrive_domain::shard::{MoveMode, PlacementEpoch, PlacementState, Shard, VerifyMode};
use rustdrive_domain::{OrgId, PlanStatus, TenantId};
use rustdrive_postgres::DbSettings;
use rustdrive_postgres::catalog::admin::CatalogAdmin;
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgTenantDirectory};
use rustdrive_postgres::shard_admin::ShardAdmin;
use sqlx::{Connection, Executor, PgConnection};
use time::Date;
use time::macros::date;
use uuid::Uuid;

const MARKER: &str = "MARKER-5c1e-tenant-content";

struct World {
    dbs: Vec<TestDb>,
    catalog_db: CatalogDb,
    services: OperatorServices,
}

fn org_of(t: TenantId) -> String {
    format!("org-{}", t.as_uuid().simple())
}

async fn place(catalog: &CatalogDb, t: TenantId, on: &str, state: &str) {
    sqlx::query(
        "INSERT INTO tenant_placements (tenant_id, org_id, short_id, shard_id, epoch, state)
         VALUES ($1, $2, $3, $4, 1, $5)",
    )
    .bind(t.as_uuid())
    .bind(org_of(t))
    .bind(t.as_uuid().simple().to_string())
    .bind(on)
    .bind(state)
    .execute(catalog.pool())
    .await
    .unwrap();
}

/// A catalog with shards s0 and s1, tenant 1 on s0 and tenant 2 (moving to s0) on s1.
async fn world() -> Option<World> {
    let catalog_test = empty_db().await?;
    let catalog_db = CatalogDb::connect_lazy(&DbSettings {
        url: catalog_test.url.clone(),
        max_connections: 4,
    })
    .unwrap();
    catalog_db.migrate().await.unwrap();
    let directory = Arc::new(PgTenantDirectory::new(
        &catalog_db,
        Arc::new(FakeIds::default()),
    ));
    let (s0, s1) = (shard_db().await.unwrap(), shard_db().await.unwrap());
    for id in ["s0", "s1"] {
        directory
            .register_shard(&Shard::open(shard(id)))
            .await
            .unwrap();
    }
    for (n, db, on) in [(1, &s0, "s0"), (2, &s1, "s1")] {
        seed(db, tenant(n), 2).await;
        set_residency(db, tenant(n), "active", Duration::ZERO).await;
        place(
            &catalog_db,
            tenant(n),
            on,
            if n == 1 { "active" } else { "moving" },
        )
        .await;
    }
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::default());
    let services = OperatorServices {
        catalog: Arc::new(CatalogAdmin::new(&catalog_db)),
        directory,
        shards: vec![served("s0", &s0), served("s1", &s1)],
        shard_timeout: operator::API_SHARD_TIMEOUT,
        probe_timeout: Duration::from_secs(1),
        node: NodeInfo {
            version: "test".into(),
            roles: vec!["api".into()],
            started_at: clock.now(),
        },
        clock,
        cache: AnswerCache::disabled(),
        limit: None,
    };
    Some(World {
        dbs: vec![catalog_test, s0, s1],
        catalog_db,
        services,
    })
}

fn served(id: &str, db: &TestDb) -> OperatorShard {
    OperatorShard {
        id: shard(id),
        reports: Arc::new(ShardAdmin::new(db)),
        probe: None,
    }
}

fn op() -> OperatorContext {
    OperatorContext::trusted_host("cli:test")
}

async fn start_move(catalog: &CatalogDb, id: u128, t: TenantId) -> MoveId {
    let id = MoveId(Uuid::from_u128(id));
    PgMoveStore::new(catalog)
        .create(&NewMove {
            id,
            tenant: t,
            from: shard("s1"),
            to: shard("s0"),
            from_epoch: PlacementEpoch(1),
            mode: MoveMode::Online,
            verify_mode: VerifyMode::Incremental,
            force: false,
            estimate_seconds: 5,
            started_by: "cli:ops".into(),
        })
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn counts_pages_and_moves_come_from_the_catalog() {
    let Some(w) = world().await else { return };
    let catalog = CatalogAdmin::new(&w.catalog_db);
    let counts = catalog.tenant_counts().await.unwrap();
    assert_eq!((counts[&shard("s0")], counts[&shard("s1")]), (1, 1));
    let states = catalog.placement_counts().await.unwrap();
    assert_eq!(states[&PlacementState::Moving], 1);

    let first = catalog
        .placements_page(&PlacementFilter::default(), &PageRequest::first(1))
        .await
        .unwrap();
    let rest = catalog
        .placements_page(
            &PlacementFilter::default(),
            &PageRequest::after(first.next.clone().unwrap(), 1),
        )
        .await
        .unwrap();
    assert_eq!(rest.next, None);
    let orgs: BTreeSet<String> = first
        .items
        .iter()
        .chain(&rest.items)
        .map(|p| p.org.as_str().to_owned())
        .collect();
    assert_eq!(orgs.len(), 2);
    let on_s1 = PlacementFilter {
        shard: Some(shard("s1")),
        state: Some(PlacementState::Moving),
    };
    let filtered = catalog
        .placements_page(&on_s1, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(filtered.items[0].tenant, tenant(2));

    let first_move = start_move(&w.catalog_db, 1, tenant(2)).await;
    sqlx::query("UPDATE tenant_moves SET step = 'aborted', finished_at = now() WHERE id = $1")
        .bind(first_move.0)
        .execute(w.catalog_db.pool())
        .await
        .unwrap();
    let second = start_move(&w.catalog_db, 2, tenant(2)).await;
    let unfinished = catalog
        .moves_page(MoveListing::Unfinished, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(unfinished.items.len(), 1);
    assert_eq!(unfinished.items[0].id, second);
    assert_eq!(
        unfinished.items[0].org.as_ref().unwrap().as_str(),
        org_of(tenant(2))
    );
    let page = catalog
        .moves_page(MoveListing::All, &PageRequest::first(1))
        .await
        .unwrap();
    let next = catalog
        .moves_page(MoveListing::All, &PageRequest::after(page.next.unwrap(), 1))
        .await
        .unwrap();
    assert_eq!([page.items[0].id, next.items[0].id], [second, first_move]);
    assert_eq!(catalog.moves_of(tenant(2), 20).await.unwrap().len(), 2);
    let by_step = catalog.unfinished_by_step().await.unwrap();
    assert_eq!(by_step.values().sum::<u64>(), 1);
}

#[tokio::test]
async fn the_reports_cover_both_shards_and_one_tenant() {
    let Some(w) = world().await else { return };
    let s = &w.services;
    let usage = operator::usage(s, &op(), 10).await.unwrap();
    assert_eq!(usage.shards_failed.len(), 0);
    assert_eq!(usage.shards.len(), 2);
    assert!(usage.top.iter().all(|t| t.bytes > 0));
    let page = operator::tenants(
        s,
        &op(),
        &PlacementFilter::default(),
        &PageRequest::first(10),
    )
    .await
    .unwrap();
    assert_eq!(page.tenants.len(), 2);
    assert!(page.tenants.iter().all(|t| t.size.is_some()));
    assert!(
        page.tenants.iter().all(|t| t.routes.share_link == 0),
        "no catalog keys yet"
    );
    let detail = operator::tenant(s, &op(), &OrgId::new(org_of(tenant(1))))
        .await
        .unwrap();
    assert_eq!(detail.audit.unwrap().status.as_deref(), Some("ok"));
}

#[tokio::test]
async fn quota_figures_and_snapshots_come_from_each_tenants_shard() {
    let Some(w) = world().await else { return };
    let s = &w.services;
    let (t1, t2) = (tenant(1).as_uuid(), tenant(2).as_uuid());
    let s0 = &w.dbs[1];
    for sql in [
        format!(
            "UPDATE tenant_quotas SET override_bytes = 4096, override_reason = 'trial'
             WHERE tenant_id = '{t1}'"
        ),
        format!(
            "UPDATE tenant_usage SET logical_bytes = 3500, level = 80 WHERE tenant_id = '{t1}'"
        ),
        format!(
            "INSERT INTO usage_snapshots (tenant_id, day, logical_bytes, peak_bytes,
                                          reserved_bytes, physical_bytes, versions, plan,
                                          limit_bytes)
             VALUES ('{t1}', DATE '2026-12-12', 7, 9, 1, 6, 2, 'pro', 4096)"
        ),
    ] {
        execute(s0, &sql).await;
    }
    // Tenant 2 has no quota rows: no limit, nothing logical.
    for table in ["tenant_quotas", "tenant_usage"] {
        execute(
            &w.dbs[2],
            &format!("DELETE FROM {table} WHERE tenant_id = '{t2}'"),
        )
        .await;
    }

    let one = operator::tenant(s, &op(), &OrgId::new(org_of(tenant(1))))
        .await
        .unwrap();
    let size = one.size.unwrap();
    assert_eq!(
        size.quota_bytes,
        Some(4096),
        "the override wins over the plan"
    );
    assert_eq!(size.quota.logical_bytes, 3500);
    assert_eq!(size.quota.plan.unwrap().as_str(), "pro");
    assert_eq!(size.quota.plan_status, Some(PlanStatus::Operator));
    assert_eq!(size.quota.level.percent(), 80);
    let two = operator::tenant(s, &op(), &OrgId::new(org_of(tenant(2))))
        .await
        .unwrap();
    let size = two.size.unwrap();
    assert_eq!((size.quota_bytes, size.quota.logical_bytes), (None, 0));
    assert_eq!(size.quota.plan, None);
    assert!(size.bytes > 0, "the physical bytes are still read");

    let range = |from: Date, to: Date| SnapshotQuery {
        org: None,
        from: Some(from),
        to: Some(to),
    };
    let page = operator::usage_snapshots(
        s,
        &op(),
        &range(date!(2026 - 12 - 12), date!(2026 - 12 - 13)),
        &PageRequest::first(10),
    )
    .await
    .unwrap();
    assert_eq!(page.shards_failed.len(), 0);
    let t1_days: Vec<_> = page
        .rows
        .iter()
        .filter(|r| r.tenant == tenant(1))
        .map(|r| (r.day, r.physical_bytes, r.shard.as_str()))
        .collect();
    assert_eq!(
        t1_days,
        [
            (date!(2026 - 12 - 12), 6, "s0"),
            (date!(2026 - 12 - 13), 5, "s0")
        ]
    );
    assert!(
        page.rows
            .iter()
            .any(|r| r.tenant == tenant(2) && r.shard.as_str() == "s1")
    );
    let only = SnapshotQuery {
        org: Some(OrgId::new(org_of(tenant(2)))),
        ..range(date!(2026 - 12 - 13), date!(2026 - 12 - 13))
    };
    let page = operator::usage_snapshots(s, &op(), &only, &PageRequest::first(10))
        .await
        .unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.rows[0].tenant, tenant(2));
}

/// Text and JSON columns of the tenant tables (those with a `tenant_id` column, and `tenants`),
/// read from the migrated schema so a new table or column is covered without a list to keep.
const TENANT_TEXT_COLUMNS: &str = "
    SELECT c.table_name::text, c.column_name::text, c.data_type::text, c.udt_name::text
    FROM information_schema.columns c
    JOIN information_schema.tables t
      ON t.table_schema = c.table_schema AND t.table_name = c.table_name
    WHERE c.table_schema = current_schema() AND t.table_type = 'BASE TABLE'
      AND (c.data_type IN ('text', 'character varying', 'json', 'jsonb')
           OR c.udt_name IN ('_text', '_varchar'))
      AND (c.table_name = 'tenants' OR EXISTS (
            SELECT 1 FROM information_schema.columns k
            WHERE k.table_schema = c.table_schema AND k.table_name = c.table_name
              AND k.column_name = 'tenant_id'))
    ORDER BY 1, 2";

/// The tenant tables' CHECK constraints, dropped so that even a column limited to codes takes
/// the marker: what the schema allows today is not what an answer may echo tomorrow.
const TENANT_CHECKS: &str = "
    SELECT r.relname::text, c.conname::text
    FROM pg_constraint c JOIN pg_class r ON r.oid = c.conrelid
    WHERE c.contype = 'c' AND r.relnamespace = current_schema()::regnamespace
      AND (r.relname = 'tenants' OR EXISTS (
            SELECT 1 FROM pg_attribute a
            WHERE a.attrelid = r.oid AND a.attname = 'tenant_id' AND NOT a.attisdropped))";

/// Columns the reports read as codes or IDs Rustdrive writes, not tenant content: an answer
/// names them by design (K12), or they select the rows it counts. Marking them would empty the
/// answers and the test would pass for nothing.
const REPORTED: [&str; 7] = [
    "audit_verify_progress.status",
    "blobs.state",
    "jobs.kind",
    "jobs.state",
    "tenant_residency.state",
    "tenants.org_id",
    "tenants.short_id",
];

/// Columns the K14 scenario names; each must take the marker (a sample: every text column of
/// every tenant table does, but [`REPORTED`]).
const MUST_MARK: [&str; 14] = [
    "audit_verify_progress.failure_reason",
    "comments.body",
    "groups.name",
    "hook_components.name",
    "jobs.last_error",
    "jobs.payload",
    "labels.name",
    "metadata.doc",
    "nodes.name",
    "share_links.created_by",
    "sites.slug",
    "tenants.name",
    "versions.label",
    "webhook_subscriptions.target_url",
];

/// Writes a marker into every text and JSON column of every tenant table on `db` but
/// [`REPORTED`] (each row a distinct value, so unique keys hold), with triggers, foreign-key
/// checks and CHECK constraints off. Returns the `table.column` names marked.
async fn mark_tenant_tables(db: &TestDb) -> BTreeSet<String> {
    let mut conn = PgConnection::connect(&db.url).await.unwrap();
    conn.execute("SET session_replication_role = replica")
        .await
        .unwrap();
    let checks: Vec<(String, String)> = sqlx::query_as(TENANT_CHECKS)
        .fetch_all(&mut conn)
        .await
        .unwrap();
    for (table, check) in checks {
        let sql = format!(r#"ALTER TABLE "{table}" DROP CONSTRAINT "{check}""#);
        conn.execute(sqlx::AssertSqlSafe(sql)).await.unwrap();
    }
    let columns: Vec<(String, String, String, String)> = sqlx::query_as(TENANT_TEXT_COLUMNS)
        .fetch_all(&mut conn)
        .await
        .unwrap();
    let mut marked = BTreeSet::new();
    for (table, column, data_type, udt) in columns {
        let name = format!("{table}.{column}");
        if REPORTED.contains(&name.as_str()) {
            continue;
        }
        let text = format!("'{MARKER}-' || substr(md5(random()::text), 1, 8)");
        let value = match (data_type.as_str(), udt.as_str()) {
            ("jsonb", _) => format!("jsonb_build_object('m', {text})"),
            ("json", _) => format!("json_build_object('m', {text})"),
            (_, "_text" | "_varchar") => format!("ARRAY[{text}]"),
            _ => text,
        };
        let sql = format!(r#"UPDATE "{table}" SET "{column}" = {value}"#);
        if conn.execute(sqlx::AssertSqlSafe(sql)).await.is_ok() {
            marked.insert(name);
        }
    }
    marked
}

/// Every text and JSON column of every tenant table on both shards, and every catalog field
/// the reads come near, holds the marker; no answer does.
#[tokio::test]
async fn seeded_tenant_content_never_appears_in_an_operator_answer() {
    let Some(w) = world().await else { return };
    let move_id = start_move(&w.catalog_db, 3, tenant(2)).await;
    let pool = w.catalog_db.pool();
    sqlx::query(
        "UPDATE tenant_moves SET lease_owner = $2, lease_until = now() + interval '1 hour',
             verification = $3, replication = $4,
             error = NULL WHERE id = $1",
    )
    .bind(move_id.0)
    .bind(MARKER)
    .bind(serde_json::json!({"tables": [{"table": MARKER, "matches": true}]}))
    .bind(serde_json::json!({"slot": MARKER, "sync_restarts": 1, "pass1": {"after": MARKER}}))
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO routing_keys (kind, key, tenant_id) VALUES ('site_slug', $1, $2)")
        .bind(MARKER)
        .bind(tenant(1).as_uuid())
        .execute(pool)
        .await
        .unwrap();
    for db in &w.dbs[1..] {
        let failed = "UPDATE audit_verify_progress \
                      SET status = 'failed', failed_seq = 1, failure_reason = 'hash'";
        execute(db, failed).await;
        execute(db, "UPDATE jobs SET state = 'dead'").await;
        let marked = mark_tenant_tables(db).await;
        for column in MUST_MARK {
            assert!(marked.contains(column), "{column} not marked: {marked:?}");
        }
        assert!(marked.len() > 150, "only {} columns marked", marked.len());
    }
    let s = &w.services;
    let page = PageRequest::first(10);
    let org = OrgId::new(org_of(tenant(1)));
    let answers = [
        format!("{:?}", operator::overview(s, &op()).await.unwrap()),
        format!("{:?}", operator::shards(s, &op()).await.unwrap()),
        format!(
            "{:?}",
            operator::tenants(s, &op(), &PlacementFilter::default(), &page)
                .await
                .unwrap()
        ),
        format!("{:?}", operator::tenant(s, &op(), &org).await.unwrap()),
        format!(
            "{:?}",
            operator::moves(s, &op(), MoveListing::All, &page)
                .await
                .unwrap()
        ),
        format!(
            "{:?}",
            operator::move_detail(s, &op(), move_id).await.unwrap()
        ),
        format!("{:?}", operator::usage(s, &op(), 20).await.unwrap()),
        format!("{:?}", operator::jobs(s, &op()).await.unwrap()),
        format!(
            "{:?}",
            operator::usage_snapshots(s, &op(), &all_days(), &page)
                .await
                .unwrap()
        ),
    ];
    for answer in &answers {
        assert!(!answer.contains(MARKER), "{answer}");
    }
    assert!(answers[2].contains("site_slug: 1"), "the key is counted");
    // The marked rows are still read: the answers above are not empty.
    let usage = operator::usage(s, &op(), 20).await.unwrap();
    assert_eq!(usage.shards_failed.len(), 0, "{:?}", usage.shards_failed);
    assert_eq!(usage.top.len(), 2);
    assert!(usage.top.iter().all(|t| t.bytes > 0));
    let jobs = operator::jobs(s, &op()).await.unwrap();
    assert!(jobs.rows.iter().any(|r| r.dead > 0), "{jobs:?}");
    let overview = operator::overview(s, &op()).await.unwrap();
    assert_eq!(overview.audit.failed, 2);
    let detail = operator::tenant(s, &op(), &org).await.unwrap();
    assert_eq!(detail.audit.unwrap().status.as_deref(), Some("failed"));
}

fn all_days() -> SnapshotQuery {
    SnapshotQuery {
        org: None,
        from: Some(date!(2026 - 01 - 01)),
        to: Some(date!(2026 - 12 - 31)),
    }
}
