//! The operator API's reads over Postgres (tui-console K21, "Postgres" row): `CatalogAdmin`
//! as `OperatorCatalog` and `ShardAdmin` as `ShardReports` with a catalog and two shards, the
//! operator use cases over them, keyset pages, and a marker seeded into every tenant-content
//! field the reads come near (K14) that no answer carries.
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
    self, AnswerCache, NodeInfo, OperatorContext, OperatorServices, OperatorShard,
};
use rustdrive_application::ports::Clock;
use rustdrive_application::ports::operator_catalog::{
    MoveListing, OperatorCatalog, PlacementFilter,
};
use rustdrive_application::ports::page::PageRequest;
use rustdrive_application::ports::tenant_moves::{MoveId, MoveStore, NewMove};
use rustdrive_domain::shard::{MoveMode, PlacementEpoch, PlacementState, Shard, VerifyMode};
use rustdrive_domain::{OrgId, TenantId};
use rustdrive_postgres::DbSettings;
use rustdrive_postgres::catalog::admin::CatalogAdmin;
use rustdrive_postgres::catalog::{CatalogDb, PgMoveStore, PgTenantDirectory};
use rustdrive_postgres::shard_admin::ShardAdmin;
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

/// Every tenant-content field the operator reads come near holds the marker; no answer does.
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
    let marked = [
        "UPDATE audit_verify_progress SET status = 'failed', failed_seq = 1, failure_reason = 'hash'"
            .to_owned(),
        format!("UPDATE nodes SET name = '{MARKER}' || id"),
    ];
    for db in &w.dbs[1..] {
        for sql in &marked {
            execute(db, sql).await;
        }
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
    ];
    for answer in &answers {
        assert!(!answer.contains(MARKER), "{answer}");
    }
    assert!(answers[2].contains("site_slug: 1"), "the key is counted");
}
