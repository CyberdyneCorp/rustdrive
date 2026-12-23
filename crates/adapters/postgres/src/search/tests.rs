//! The statement's shape and its plans (tasks 6.3, 6.5). The `EXPLAIN` tests need
//! `RUSTDRIVE_TEST_DATABASE_URL` and skip without it (or fail, when `RUSTDRIVE_REQUIRE_DATABASE`
//! is set); the behavior against the fake is in `tests/search.rs`.

use rustdrive_application::ports::{SearchOrder, SearchOrderKey, SearchScope};
use rustdrive_domain::{DriveId, FilterAst, NodeId, SubjectId, TenantId};
use sqlx::{Connection, PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{CAPS, Page};
use crate::{Database, DbSettings};

fn scope(drives: Vec<DriveId>, roots: Vec<NodeId>) -> SearchScope {
    SearchScope {
        tenant: TenantId::from_uuid(Uuid::from_u128(0xA)),
        caller: SubjectId::new("alice"),
        drives,
        roots,
    }
}

fn push(
    qb: &mut QueryBuilder<Postgres>,
    scope: &SearchScope,
    filter: &FilterAst,
    order: SearchOrder,
) {
    let page = Page {
        scope,
        filter,
        order,
        after: None,
        limit: 200,
    };
    page.push(qb, CAPS).unwrap();
}

fn sql(scope: &SearchScope, query: &str) -> String {
    let mut qb = QueryBuilder::<Postgres>::new("");
    let filter = FilterAst::parse(query).unwrap();
    // Any order but the last change's: one plain statement.
    let order = SearchOrder {
        key: SearchOrderKey::Created,
        descending: true,
    };
    push(&mut qb, scope, &filter, order);
    qb.sql().as_str().to_owned()
}

#[test]
fn every_statement_carries_the_ports_guarantees() {
    let drive = DriveId::from_uuid(Uuid::from_u128(1));
    let root = NodeId::from_uuid(Uuid::from_u128(2));
    let both = sql(&scope(vec![drive], vec![root]), "starred");
    for clause in [
        "n.tenant_id = $1",
        "n.parent_id IS NOT NULL",
        "NOT n.quarantined",
        "n.trashed_at IS NULL",
        "n.drive_id = ANY($2)",
        "n.path <@ ARRAY(SELECT r.path FROM nodes r WHERE r.tenant_id = $3 AND r.id = ANY($4))",
        "ORDER BY n.created_at DESC, n.id DESC",
    ] {
        assert!(both.contains(clause), "{clause} not in {both}");
    }
    let drives_only = sql(&scope(vec![drive], Vec::new()), "starred");
    assert!(!drives_only.contains("ARRAY(SELECT"), "{drives_only}");
    let roots_only = sql(&scope(Vec::new(), vec![root]), "starred");
    assert!(!roots_only.contains("drive_id = ANY"), "{roots_only}");
    let trashed = sql(&scope(vec![drive], Vec::new()), "NOT trashed");
    assert!(!trashed.contains("n.trashed_at IS NULL"), "{trashed}");
    assert!(
        trashed.contains("NOT (n.trashed_at IS NOT NULL)"),
        "{trashed}"
    );
}

/// A fresh database, dropped again when the test ends (pass or fail).
struct PlanDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl Drop for PlanDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = PgConnection::connect(&url).await.unwrap();
                let sql = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .execute(&mut admin)
                    .await
                    .unwrap();
            });
        });
        let _ = cleanup.join();
    }
}

/// The admin URL of the test server; `None` (with a `skipping` line) when it is unset. Panics
/// instead when `RUSTDRIVE_REQUIRE_DATABASE` is set, so CI cannot pass these tests by skipping.
fn database_url() -> Option<String> {
    let url = std::env::var("RUSTDRIVE_TEST_DATABASE_URL").ok();
    if url.is_none() {
        assert!(
            std::env::var_os("RUSTDRIVE_REQUIRE_DATABASE").is_none(),
            "RUSTDRIVE_REQUIRE_DATABASE is set but RUSTDRIVE_TEST_DATABASE_URL is not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
    }
    url
}

async fn fresh_db() -> Option<PlanDb> {
    let admin_url = database_url()?;
    let name = format!(
        "rd_test_search_plan_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
    );
    let mut admin = PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 2,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(PlanDb {
        db,
        admin_url,
        name,
    })
}

const DRIVE: DriveId = DriveId::from_uuid(Uuid::from_u128(0xD1));

/// `files` files in one drive, a `legal.contract` document on each (ten of them `signed`) and
/// one file named `needle-report.pdf`; analyzed.
async fn seed(db: &Database, files: i32) {
    let (tenant, root) = (Uuid::from_u128(0xA), Uuid::from_u128(0xF1));
    let mut tx = db.pool().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, convergence_secret_wrapped,
                              locator_secret_wrapped, object_secret_wrapped)
         VALUES ($1, 'org-a', 'Org', 'a', 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(tenant)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by)
         VALUES ($1, $2, 'personal', 'alice', 'My Drive', $3, 'alice')",
    )
    .bind(tenant)
    .bind(DRIVE.as_uuid())
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, kind, name, path, depth, created_by)
         VALUES ($1, $3, $2, 'folder', 'My Drive', text2ltree(replace($3::text, '-', '')), 0,
                 'alice')",
    )
    .bind(tenant)
    .bind(DRIVE.as_uuid())
    .bind(root)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "WITH ids AS (SELECT i, gen_random_uuid() AS id FROM generate_series(1, $4) i)
         INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            mime_type, size, created_by)
         SELECT $1, id, $2, $3,
                'file', CASE WHEN i = 77 THEN 'needle-report.pdf' ELSE 'file-' || i || '.txt' END,
                text2ltree(replace($3::text, '-', '') || '.' || replace(id::text, '-', '')), 1,
                'text/plain', i, 'alice'
         FROM ids",
    )
    .bind(tenant)
    .bind(DRIVE.as_uuid())
    .bind(root)
    .bind(files)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO metadata (tenant_id, node_id, namespace, doc, updated_by)
         SELECT tenant_id, id, 'legal.contract',
                jsonb_build_object('status', CASE WHEN size BETWEEN 10 AND 19 THEN 'signed'
                                                  ELSE 'draft' END,
                                   'value', size),
                'alice'
         FROM nodes WHERE tenant_id = $1 AND parent_id IS NOT NULL",
    )
    .bind(tenant)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("ANALYZE nodes, metadata")
        .execute(db.pool())
        .await
        .unwrap();
}

async fn plan(db: &Database, scope: &SearchScope, query: &str) -> String {
    let mut qb =
        QueryBuilder::<Postgres>::new("EXPLAIN (ANALYZE, COSTS OFF, TIMING OFF, SUMMARY OFF) ");
    let filter = FilterAst::parse(query).unwrap();
    push(&mut qb, scope, &filter, SearchOrder::default());
    let lines: Vec<String> = qb.build_query_scalar().fetch_all(db.pool()).await.unwrap();
    lines.join("\n")
}

/// Whether the second step of a search, which reads `nodes` without a bound, never ran.
fn skips_a_scan_of_nodes(plan: &str) -> bool {
    plan.lines()
        .any(|line| line.contains(" on nodes") && line.contains("never executed"))
}

/// On a tenant with many nodes, an equality on a metadata value is answered by the GIN index
/// on `metadata.doc` (task 6.3) and `name ~` by the trigram index on `nodes.name` (task 6.5).
#[tokio::test]
async fn selective_terms_use_the_gin_and_trigram_indexes() {
    let Some(test) = fresh_db().await else {
        return;
    };
    seed(&test.db, 20_000).await;
    let scope = scope(vec![DRIVE], Vec::new());
    let metadata = plan(
        &test.db,
        &scope,
        r#"metadata.legal.contract.status = "signed""#,
    )
    .await;
    assert!(metadata.contains("metadata_doc"), "{metadata}");
    assert!(!skips_a_scan_of_nodes(&metadata), "{metadata}");
    // A frequent match is found among the newest nodes: the search of all nodes never starts.
    let frequent = plan(
        &test.db,
        &scope,
        r#"metadata.legal.contract.status = "draft""#,
    )
    .await;
    assert!(skips_a_scan_of_nodes(&frequent), "{frequent}");
    let by_name = plan(&test.db, &scope, r#"name ~ "needle""#).await;
    assert!(by_name.contains("nodes_name_trgm"), "{by_name}");
    // A rare name is found from the list alone: the walk through the tenant never starts.
    assert!(skips_a_scan_of_nodes(&by_name), "{by_name}");
}
