//! `PgSearchIndex` against PostgreSQL (tasks 6.3, 6.5): every case runs on the same fixture in
//! PostgreSQL and in `FakeSearchIndex`, the executable reference of the port's semantics, and
//! the two must return the same nodes in the same order. A few cases also pin the expected
//! names, so the two cannot agree on a wrong answer.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (a role allowed to create databases); skipped otherwise,
//! or failed when `RUSTDRIVE_REQUIRE_DATABASE` is set.
//! Each test runs in its own fresh database, dropped again afterwards.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::collections::BTreeMap;
use std::sync::Arc;

use rustdrive_application::fakes::{FakeSearchIndex, FakeState};
use rustdrive_application::ports::{
    SearchCursor, SearchIndex, SearchOrder, SearchOrderKey, SearchScope,
};
use rustdrive_domain::{
    DriveId, FilterAst, Label, LabelColor, LabelId, LabelName, MetadataDoc, MetadataEntry,
    Namespace, NewNode, Node, NodeId, NodeKind, NodeName, SubjectId, TenantId, Timestamp, Trash,
};
use rustdrive_postgres::{Database, DbSettings, PgSearchIndex};
use serde_json::{Value, json};
use sqlx::Connection;
use time::Duration;
use time::macros::datetime;
use tokio::sync::Mutex;
use uuid::Uuid;

/// A fresh database, dropped again when the test ends (pass or fail).
struct TestDb {
    db: Database,
    admin_url: String,
    name: String,
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (url, name) = (self.admin_url.clone(), self.name.clone());
        let cleanup = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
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

async fn fresh_db() -> Option<TestDb> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let admin_url = database_url()?;
    let name = format!(
        "rd_test_search_{}_{}_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    );
    let mut admin = sqlx::PgConnection::connect(&admin_url).await.unwrap();
    // `name` is letters, digits and underscores only, so interpolating it is safe.
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let (base, _) = admin_url.rsplit_once('/').unwrap();
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{name}"),
        max_connections: 4,
    })
    .unwrap();
    db.migrate().await.unwrap();
    Some(TestDb {
        db,
        admin_url,
        name,
    })
}

const EPOCH: Timestamp = datetime!(2026-10-01 00:00 UTC);
const TENANT: TenantId = TenantId::from_uuid(Uuid::from_u128(0xA));
const OTHER_TENANT: TenantId = TenantId::from_uuid(Uuid::from_u128(0xB));

/// The same nodes, labels, stars and documents in PostgreSQL and in the fake.
///
/// alice's drive: `a.pdf`, `b.txt` (modified last), `docs/` holding `c.pdf` (created by bob) and
/// `sub/Q4 Report.PDF`, `50%_off.txt`, `x`, `été.txt`, a quarantined `q.pdf` and a trashed
/// `t.pdf`. bob's drive holds `d.pdf`; the other tenant's drive `e.pdf`.
struct Fixture {
    db: TestDb,
    pg: PgSearchIndex,
    /// The same, with a first step that finds nothing: it always takes the second.
    walking: PgSearchIndex,
    fake: FakeSearchIndex,
    ids: BTreeMap<String, NodeId>,
    alice_drive: DriveId,
}

/// One node to seed: name, parent name (`None` for a drive root), kind, size, MIME type.
struct Seed {
    name: &'static str,
    parent: Option<&'static str>,
    folder: bool,
    size: u64,
    mime: Option<&'static str>,
    creator: &'static str,
}

const fn file(name: &'static str, parent: &'static str, size: u64, mime: &'static str) -> Seed {
    Seed {
        name,
        parent: Some(parent),
        folder: false,
        size,
        mime: Some(mime),
        creator: "alice",
    }
}

const fn folder(name: &'static str, parent: Option<&'static str>) -> Seed {
    Seed {
        name,
        parent,
        folder: true,
        size: 0,
        mime: None,
        creator: "alice",
    }
}

const PDF: &str = "application/pdf";

fn seeds() -> Vec<(DriveId, TenantId, Vec<Seed>)> {
    let drive = |n| DriveId::from_uuid(Uuid::from_u128(n));
    let c_pdf = Seed {
        creator: "bob",
        ..file("c.pdf", "docs", 20, PDF)
    };
    vec![
        (
            drive(0xD1),
            TENANT,
            vec![
                folder("alice-root", None),
                file("a.pdf", "alice-root", 10, PDF),
                file("b.txt", "alice-root", 30, "text/plain"),
                folder("docs", Some("alice-root")),
                c_pdf,
                folder("sub", Some("docs")),
                file("Q4 Report.PDF", "sub", 1_048_576, PDF),
                file("50%_off.txt", "alice-root", 7, "text/plain"),
                file("x", "alice-root", 1, "application/octet-stream"),
                file("été.txt", "alice-root", 3, "text/plain"),
                file("q.pdf", "alice-root", 5, PDF),
                file("t.pdf", "alice-root", 5, PDF),
            ],
        ),
        (
            drive(0xD2),
            TENANT,
            vec![folder("bob-root", None), file("d.pdf", "bob-root", 40, PDF)],
        ),
        (
            drive(0xD3),
            OTHER_TENANT,
            vec![
                folder("other-root", None),
                file("e.pdf", "other-root", 40, PDF),
            ],
        ),
    ]
}

/// Builds the nodes: IDs and times in creation order, microsecond precision like PostgreSQL.
fn nodes() -> (Vec<Node>, BTreeMap<String, NodeId>) {
    let mut out: Vec<Node> = Vec::new();
    let mut ids = BTreeMap::new();
    let mut seq = 0u32;
    for (drive, tenant, seeds) in seeds() {
        for seed in seeds {
            seq += 1;
            let at = EPOCH + Duration::minutes(seq.into());
            let new = NewNode {
                id: NodeId::from_uuid(Uuid::from_u128(0x1000 + u128::from(seq))),
                kind: if seed.folder {
                    NodeKind::Folder
                } else {
                    NodeKind::File
                },
                name: NodeName::parse(seed.name).unwrap(),
                created_by: SubjectId::new(seed.creator),
                at,
            };
            let mut node = Node::root(tenant, drive, new);
            if let Some(parent) = seed.parent {
                let parent = out.iter().find(|n| n.name.as_str() == parent).unwrap();
                node.parent = Some(parent.id);
                node.depth = parent.depth + 1;
            }
            node.size = seed.size;
            node.mime_type = seed.mime.map(str::to_owned);
            ids.insert(seed.name.to_owned(), node.id);
            out.push(node);
        }
    }
    let b = out.iter_mut().find(|n| n.name.as_str() == "b.txt").unwrap();
    b.updated_at = EPOCH + Duration::days(1);
    let t = out.iter_mut().find(|n| n.name.as_str() == "t.pdf").unwrap();
    t.trash = Some(Trash {
        at: EPOCH,
        by: SubjectId::new("alice"),
        root: t.id,
    });
    (out, ids)
}

/// `(node, namespace, document)`.
fn documents() -> Vec<(&'static str, &'static str, Value)> {
    vec![
        (
            "a.pdf",
            "legal.contract",
            json!({"status": "signed", "value": 100, "party": {"name": "Acme"},
                   "items": [{"n": "x"}], "signed_on": "2026-10-01", "done": false}),
        ),
        (
            "b.txt",
            "legal.contract",
            json!({"status": "draft", "value": "100", "flag": null, "done": true}),
        ),
        (
            "c.pdf",
            "legal.contract",
            json!({"status": ["signed"], "value": 10000.5, "signed_on": "2026-11-15"}),
        ),
        (
            "docs",
            "legal.contract",
            json!({"status": "archived", "value": -3, "party": "none"}),
        ),
        ("a.pdf", "ai.review", json!({"status": "signed"})),
        ("e.pdf", "legal.contract", json!({"status": "signed"})),
    ]
}

/// `(label id, tenant, name, nodes)`.
fn labels() -> Vec<(u128, TenantId, &'static str, Vec<&'static str>)> {
    vec![
        (1, TENANT, "Finance", vec!["a.pdf", "docs"]),
        (2, TENANT, "finance-2", vec!["c.pdf"]),
        (3, OTHER_TENANT, "finance", vec!["e.pdf"]),
    ]
}

/// `(subject, node)`.
const STARS: [(&str, &str); 2] = [("alice", "b.txt"), ("bob", "c.pdf")];

impl Fixture {
    async fn new() -> Option<Self> {
        let db = fresh_db().await?;
        let (nodes, ids) = nodes();
        let mut fake = FakeState::default();
        seed_pg(&db.db, &nodes, &ids).await;
        seed_fake(&mut fake, &nodes, &ids);
        let alice_drive = nodes[0].drive;
        Some(Self {
            pg: PgSearchIndex::new(&db.db),
            walking: PgSearchIndex::new(&db.db).with_first_step_of(0),
            fake: FakeSearchIndex::new(Arc::new(Mutex::new(fake))),
            db,
            ids,
            alice_drive,
        })
    }

    fn id(&self, name: &str) -> NodeId {
        self.ids[name]
    }

    fn alice(&self) -> SearchScope {
        SearchScope {
            tenant: TENANT,
            caller: SubjectId::new("alice"),
            drives: vec![self.alice_drive],
            roots: Vec::new(),
        }
    }

    fn name_of(&self, id: NodeId) -> String {
        self.ids
            .iter()
            .find(|(_, v)| **v == id)
            .map(|(k, _)| k.clone())
            .unwrap()
    }

    /// Both adapters' answers, as names; asserts they agree.
    async fn both(
        &self,
        scope: &SearchScope,
        filter: &FilterAst,
        order: SearchOrder,
        after: Option<&SearchCursor>,
        limit: usize,
    ) -> Vec<Node> {
        let pg = self
            .pg
            .candidates(scope, filter, order, after, limit)
            .await
            .unwrap();
        let fake = self
            .fake
            .candidates(scope, filter, order, after, limit)
            .await
            .unwrap();
        let names =
            |nodes: &[Node]| -> Vec<String> { nodes.iter().map(|n| self.name_of(n.id)).collect() };
        assert_eq!(
            names(&pg),
            names(&fake),
            "PostgreSQL vs fake for `{filter}` in {order:?} after {after:?}"
        );
        let walked = self
            .walking
            .candidates(scope, filter, order, after, limit)
            .await
            .unwrap();
        assert_eq!(
            names(&walked),
            names(&pg),
            "second step vs first: `{filter}`"
        );
        pg
    }

    /// The names `query` finds in `scope`, newest modification first, after checking that the
    /// fake finds the same.
    async fn search_in(&self, scope: &SearchScope, query: &str) -> Vec<String> {
        let filter = self.filter(query);
        let found = self
            .both(scope, &filter, SearchOrder::default(), None, 100)
            .await;
        found.iter().map(|n| self.name_of(n.id)).collect()
    }

    async fn search(&self, query: &str) -> Vec<String> {
        self.search_in(&self.alice(), query).await
    }

    /// Parses `query`, replacing `<name>` with the node's ID.
    fn filter(&self, query: &str) -> FilterAst {
        let mut text = query.to_owned();
        for (name, id) in &self.ids {
            text = text.replace(&format!("<{name}>"), &id.to_string());
        }
        FilterAst::parse(&text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }
}

async fn seed_pg(db: &Database, nodes: &[Node], ids: &BTreeMap<String, NodeId>) {
    let mut tx = db.pool().begin().await.unwrap();
    for tenant in [TENANT, OTHER_TENANT] {
        insert_tenant(&mut tx, tenant).await;
    }
    let mut paths: BTreeMap<NodeId, String> = BTreeMap::new();
    for node in nodes {
        let label = node.id.as_uuid().simple().to_string();
        let path = if let Some(parent) = node.parent {
            format!("{}.{label}", paths[&parent])
        } else {
            insert_drive(&mut tx, node).await;
            label
        };
        insert_node(&mut tx, node, &path, node.name.as_str() == "q.pdf").await;
        paths.insert(node.id, path);
    }
    seed_pg_labels(&mut tx, ids).await;
    for (subject, node) in STARS {
        sqlx::query("INSERT INTO node_stars (tenant_id, subject_id, node_id) VALUES ($1, $2, $3)")
            .bind(TENANT.as_uuid())
            .bind(subject)
            .bind(ids[node].as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    for (node, namespace, doc) in documents() {
        let tenant = nodes.iter().find(|n| n.id == ids[node]).unwrap().tenant;
        sqlx::query(
            "INSERT INTO metadata (tenant_id, node_id, namespace, doc, updated_by)
             VALUES ($1, $2, $3, $4, 'alice')",
        )
        .bind(tenant.as_uuid())
        .bind(ids[node].as_uuid())
        .bind(namespace)
        .bind(doc)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn insert_tenant(tx: &mut sqlx::PgConnection, tenant: TenantId) {
    let n = tenant.as_uuid().as_u128();
    sqlx::query(
        "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id,
                              convergence_secret_wrapped, locator_secret_wrapped,
                              object_secret_wrapped)
         VALUES ($1, 'org-' || $2, 'Org', $2, 'k', '\\x00', '\\x00', '\\x00')",
    )
    .bind(tenant.as_uuid())
    .bind(format!("{n:x}"))
    .execute(tx)
    .await
    .unwrap();
}

async fn seed_pg_labels(tx: &mut sqlx::PgConnection, ids: &BTreeMap<String, NodeId>) {
    for (label, tenant, name, on) in labels() {
        let label = Uuid::from_u128(label);
        sqlx::query(
            "INSERT INTO labels (tenant_id, id, name, color, created_by)
             VALUES ($1, $2, $3, '#000000', 'alice')",
        )
        .bind(tenant.as_uuid())
        .bind(label)
        .bind(name)
        .execute(&mut *tx)
        .await
        .unwrap();
        for node in on {
            sqlx::query(
                "INSERT INTO node_labels (tenant_id, node_id, label_id, added_by)
                 VALUES ($1, $2, $3, 'alice')",
            )
            .bind(tenant.as_uuid())
            .bind(ids[node].as_uuid())
            .bind(label)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
    }
}

async fn insert_drive(tx: &mut sqlx::PgConnection, root: &Node) {
    sqlx::query(
        "INSERT INTO drives (tenant_id, id, kind, owner_id, name, root_id, created_by)
         VALUES ($1, $2, 'personal', $3, 'My Drive', $4, $3)",
    )
    .bind(root.tenant.as_uuid())
    .bind(root.drive.as_uuid())
    .bind(root.name.as_str())
    .bind(root.id.as_uuid())
    .execute(tx)
    .await
    .unwrap();
}

async fn insert_node(tx: &mut sqlx::PgConnection, node: &Node, path: &str, quarantined: bool) {
    let trash = node.trash.as_ref();
    sqlx::query(
        "INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            mime_type, size, trashed_at, trashed_by, trash_root_id, created_by,
                            created_at, updated_at, quarantined)
         VALUES ($1, $2, $3, $4, $5, $6, text2ltree($7), $8, $9, $10, $11, $12, $13, $14, $15,
                 $16, $17)",
    )
    .bind(node.tenant.as_uuid())
    .bind(node.id.as_uuid())
    .bind(node.drive.as_uuid())
    .bind(node.parent.map(|p| p.as_uuid()))
    .bind(if node.is_folder() { "folder" } else { "file" })
    .bind(node.name.as_str())
    .bind(path)
    .bind(i16::try_from(node.depth).unwrap())
    .bind(node.mime_type.as_deref())
    .bind(i64::try_from(node.size).unwrap())
    .bind(trash.map(|t| t.at))
    .bind(trash.map(|t| t.by.as_str().to_owned()))
    .bind(trash.map(|t| t.root.as_uuid()))
    .bind(node.created_by.as_str())
    .bind(node.created_at)
    .bind(node.updated_at)
    .bind(quarantined)
    .execute(tx)
    .await
    .unwrap();
}

fn seed_fake(state: &mut FakeState, nodes: &[Node], ids: &BTreeMap<String, NodeId>) {
    for node in nodes {
        state.tree.nodes.insert(node.id, node.clone());
    }
    state.tree.quarantined.insert(ids["q.pdf"]);
    for (label, tenant, name, on) in labels() {
        let label = Label {
            id: LabelId::from_uuid(Uuid::from_u128(label)),
            tenant,
            name: LabelName::parse(name).unwrap(),
            color: LabelColor::parse("#000000").unwrap(),
            created_by: SubjectId::new("alice"),
            created_at: EPOCH,
        };
        for node in on {
            state.labels.on_nodes.insert((tenant, ids[node], label.id));
        }
        state.labels.labels.insert((tenant, label.id), label);
    }
    for (i, (subject, node)) in STARS.iter().enumerate() {
        let key = (TENANT, SubjectId::new(*subject), ids[*node]);
        state.stars.stars.insert(key, u64::try_from(i).unwrap());
    }
    for (node, namespace, doc) in documents() {
        let tenant = nodes.iter().find(|n| n.id == ids[node]).unwrap().tenant;
        let entry = MetadataEntry {
            tenant,
            node: ids[node],
            namespace: Namespace::parse(namespace).unwrap(),
            doc: MetadataDoc::parse(doc, 65_536).unwrap(),
            schema_version: None,
            revision: 1,
            updated_by: SubjectId::new("alice"),
            updated_at: EPOCH,
        };
        let key = (entry.tenant, entry.node, entry.namespace.clone());
        state.metadata.docs.insert(key, entry);
    }
}

/// Every query of the cross-check, `<name>` standing for that node's ID.
const QUERIES: &[&str] = &[
    // flags
    "starred",
    "trashed",
    "NOT trashed",
    "label:finance",
    "label:FINANCE",
    "label:finance-2",
    "label:nope",
    "NOT label:finance",
    // text
    r#"name = "a.pdf""#,
    r#"name ~ "PDF""#,
    r#"name ~ "q4 rep""#,
    r#"name ~ "%""#,
    r#"name ~ "_""#,
    r#"name ~ "\\""#,
    r#"name ~ "ÉTÉ""#,
    r#"name != "a.pdf""#,
    r#"name in ["b.txt", "docs", "nope"]"#,
    r#"mime = "application/pdf""#,
    r#"NOT mime = "application/pdf""#,
    r#"mime != "application/pdf""#,
    r#"mime ~ "PDF""#,
    r#"mime in ["text/plain"]"#,
    r#"owner = "bob""#,
    r#"owner != "alice""#,
    r#"owner in ["bob", "carol"]"#,
    // tree
    r#"parent = "<docs>""#,
    r#"under = "<docs>""#,
    r#"under = "<alice-root>""#,
    r#"NOT under = "<docs>""#,
    r#"under = "<e.pdf>""#,
    r#"NOT under = "<e.pdf>""#,
    r#"parent = "<alice-root>" AND NOT trashed"#,
    // times and sizes
    r#"created < "2026-10-01T00:05:00Z""#,
    r#"created >= "2026-10-01T00:05:00Z""#,
    r#"modified > "2026-10-01T12:00:00Z""#,
    r#"modified <= "2026-10-01T00:02:00Z""#,
    r#"modified = "2026-10-01T00:02:00Z""#,
    r#"created != "2026-10-01T00:02:00Z""#,
    "size >= 20",
    "size < 15.5",
    "size = 0",
    "size != 10",
    "size > 1048575.5",
    // metadata
    r#"metadata.legal.contract.status = "signed""#,
    r#"metadata.legal.contract.status != "signed""#,
    r#"NOT metadata.legal.contract.status = "signed""#,
    r#"metadata.legal.contract.status in ["draft", "archived"]"#,
    r#"metadata.legal.contract.status > "d""#,
    r#"metadata.legal.contract.status <= "draft""#,
    "metadata.legal.contract.value > 50",
    "metadata.legal.contract.value >= 100",
    "metadata.legal.contract.value = 100",
    "metadata.legal.contract.value = 100.0",
    "metadata.legal.contract.value != 100",
    "metadata.legal.contract.value < 0",
    "metadata.legal.contract.value <= 10000.5",
    r#"metadata.legal.contract.value = "100""#,
    r#"metadata.legal.contract.value in [100, "100"]"#,
    r#"metadata.legal.contract.party.name = "Acme""#,
    "metadata.legal.contract.party exists",
    r#"metadata.legal.contract.party = "none""#,
    "metadata.legal.contract.flag exists",
    "metadata.legal.contract.missing exists",
    "NOT metadata.legal.contract.missing exists",
    r#"metadata.legal.contract.items.0.n = "x""#,
    "metadata.legal.contract.items.0 exists",
    "metadata.legal.contract.items.1 exists",
    "metadata.legal.contract.done = true",
    "metadata.legal.contract.done != false",
    "metadata.legal.contract.done != true",
    r#"metadata.legal.contract.signed_on >= "2026-11-01""#,
    r#"metadata.legal.contract.signed_on < "2026-11-01""#,
    r#"metadata.ai.review.status = "signed""#,
    r#"metadata.ai.other.status = "signed""#,
    // boolean structure
    r#"mime = "application/pdf" AND size < 15"#,
    r#"name = "docs" OR size < 15"#,
    r#"(starred OR label:finance) AND NOT mime ~ "pdf""#,
    "NOT (starred OR trashed)",
    "NOT NOT starred",
    // the spec's examples
    r#"name ~ "q4" AND mime = "application/pdf" AND modified >= "2026-10-01T00:00:00Z" AND size < 1048577"#,
    r#"metadata.legal.contract.value > 10000 AND metadata.legal.contract.party exists AND metadata.legal.contract.status in ["signed","archived"]"#,
    r#"metadata.legal.contract.status = "signed" AND label:finance"#,
    r#"under = "<docs>" AND mime ~ "application/""#,
];

#[tokio::test]
async fn every_query_finds_what_the_fake_finds() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let shared = SearchScope {
        drives: Vec::new(),
        roots: vec![f.id("docs"), f.id("d.pdf")],
        ..f.alice()
    };
    let mixed = SearchScope {
        roots: vec![f.id("d.pdf")],
        ..f.alice()
    };
    let bob = SearchScope {
        caller: SubjectId::new("bob"),
        ..f.alice()
    };
    for query in QUERIES {
        for scope in [&f.alice(), &shared, &mixed, &bob] {
            f.search_in(scope, query).await;
        }
    }
}

#[tokio::test]
async fn expected_answers_pin_the_semantics() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let cases: &[(&str, &[&str])] = &[
        (r#"name ~ "q4""#, &["Q4 Report.PDF"]),
        (r#"name ~ "%""#, &["50%_off.txt"]),
        // Unicode case folding: the fake's `to_lowercase`, ILIKE under a UTF-8 collation.
        (r#"name ~ "ÉTÉ""#, &["été.txt"]),
        ("starred", &["b.txt"]),
        ("trashed", &["t.pdf"]),
        ("label:FINANCE", &["docs", "a.pdf"]),
        (r#"under = "<docs>""#, &["Q4 Report.PDF", "sub", "c.pdf"]),
        (r#"metadata.legal.contract.status = "signed""#, &["a.pdf"]),
        ("metadata.legal.contract.value > 50", &["c.pdf", "a.pdf"]),
        (r#"metadata.legal.contract.items.0.n = "x""#, &["a.pdf"]),
        ("metadata.legal.contract.flag exists", &["b.txt"]),
        (
            r#"metadata.legal.contract.status = "signed" AND label:finance"#,
            &["a.pdf"],
        ),
        (
            r#"mime != "application/pdf""#,
            &["b.txt", "été.txt", "x", "50%_off.txt"],
        ),
    ];
    for (query, expected) in cases {
        assert_eq!(f.search(query).await, *expected, "{query}");
    }
}

/// Values are bound parameters: SQL in a value is a literal string that matches nothing.
#[tokio::test]
async fn injection_attempts_match_nothing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    for query in [
        r#"name = "x' OR 1=1 --""#,
        r#"name = "x\" OR 1=1 --""#,
        r#"name ~ "' OR ''='""#,
        r#"name in ["x'); DROP TABLE nodes; --"]"#,
        r#"owner = "alice' OR 'a'='a""#,
        r#"metadata.legal.contract.status = "signed' OR '1'='1""#,
        r#"metadata.legal.contract.status > "z'::text OR true --""#,
        r#"metadata.legal.contract.status = "{\"$\": 1}""#,
        r#"metadata.legal.contract.status in ["a') OR (TRUE"]"#,
    ] {
        assert_eq!(f.search(query).await, Vec::<String>::new(), "{query}");
    }
    assert_eq!(f.search(r#"name = "x""#).await, ["x"], "the table survived");
}

#[tokio::test]
async fn the_scope_tenant_quarantine_and_drive_roots_bound_every_answer() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let everything = "NOT trashed";
    let alice = f.search(everything).await;
    assert!(
        !alice.iter().any(|n| n == "q.pdf" || n.ends_with("-root")),
        "{alice:?}"
    );
    assert!(!alice.contains(&"d.pdf".to_owned()));
    let shared = SearchScope {
        drives: Vec::new(),
        roots: vec![f.id("docs"), f.id("d.pdf")],
        ..f.alice()
    };
    let mut found = f.search_in(&shared, everything).await;
    found.sort();
    assert_eq!(found, ["Q4 Report.PDF", "c.pdf", "d.pdf", "docs", "sub"]);
    let other_tenant = SearchScope {
        tenant: OTHER_TENANT,
        ..f.alice()
    };
    assert_eq!(
        f.search_in(&other_tenant, everything).await,
        Vec::<String>::new()
    );
    let foreign_root = SearchScope {
        roots: vec![f.id("e.pdf")],
        ..f.alice()
    };
    assert!(
        !f.search_in(&foreign_root, everything)
            .await
            .contains(&"e.pdf".to_owned())
    );
    let empty = SearchScope {
        drives: Vec::new(),
        ..f.alice()
    };
    assert_eq!(f.search_in(&empty, everything).await, Vec::<String>::new());
}

#[tokio::test]
async fn every_order_pages_through_every_match_once() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let keys = [
        SearchOrderKey::Name,
        SearchOrderKey::Modified,
        SearchOrderKey::Created,
        SearchOrderKey::Size,
    ];
    for query in [
        "NOT trashed",
        "trashed OR NOT trashed",
        r#"mime ~ "pdf""#,
        r#"name ~ "pdf""#,
    ] {
        let filter = f.filter(query);
        for key in keys {
            for descending in [false, true] {
                let order = SearchOrder { key, descending };
                let all = f.both(&f.alice(), &filter, order, None, 100).await;
                let mut paged = Vec::new();
                let mut after: Option<SearchCursor> = None;
                loop {
                    let page = f.both(&f.alice(), &filter, order, after.as_ref(), 2).await;
                    let Some(last) = page.last() else { break };
                    after = Some(SearchCursor::of(last, key));
                    paged.extend(page);
                }
                assert_eq!(paged, all, "{query} {order:?}");
            }
        }
    }
    let by_name = f.filter("NOT trashed");
    let order = SearchOrder {
        key: SearchOrderKey::Name,
        descending: false,
    };
    let names: Vec<String> = f
        .both(&f.alice(), &by_name, order, None, 100)
        .await
        .iter()
        .map(|n| f.name_of(n.id))
        .collect();
    assert_eq!(
        names,
        [
            "50%_off.txt",
            "Q4 Report.PDF",
            "a.pdf",
            "b.txt",
            "c.pdf",
            "docs",
            "sub",
            "x",
            "été.txt"
        ],
        "byte order"
    );
    let none = f.both(&f.alice(), &by_name, order, None, 0).await;
    assert_eq!(none, Vec::<Node>::new());
}

#[tokio::test]
async fn a_cursor_of_another_order_is_rejected() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let filter = f.filter("NOT trashed");
    let node = f
        .both(&f.alice(), &filter, SearchOrder::default(), None, 1)
        .await
        .remove(0);
    let by_size = SearchCursor::of(&node, SearchOrderKey::Size);
    let err =
        f.pg.candidates(
            &f.alice(),
            &filter,
            SearchOrder::default(),
            Some(&by_size),
            10,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), rustdrive_application::ErrorCode::InvalidRequest);
}

/// A statement PostgreSQL keeps prepared may run a plan made for any tenant and name from its
/// sixth run on.
#[tokio::test]
async fn a_repeated_search_by_name_is_planned_for_its_own_values() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (base, _) = f.db.admin_url.rsplit_once('/').unwrap();
    // One connection, so the question below reaches the session that ran the searches.
    let db = Database::connect_lazy(&DbSettings {
        url: format!("{base}/{}", f.db.name),
        max_connections: 1,
    })
    .unwrap();
    let index = PgSearchIndex::new(&db);
    let filter = rustdrive_domain::search::parse(r#"name ~ "c.pdf""#).unwrap();
    let order = SearchOrder {
        key: SearchOrderKey::Modified,
        descending: true,
    };
    for _ in 0..7 {
        let found = index.candidates(&f.alice(), &filter, order, None, 10).await;
        assert_eq!(found.unwrap().len(), 1);
    }
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_prepared_statements WHERE statement LIKE '%ILIKE%'",
    )
    .persistent(false)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(kept, 0, "a search stays prepared");
}
