//! Task 3.7: the listing perf budget (access-control spec, "Listing latency budget"): a folder
//! of 1,000 children listed page by page answers each page within 150 ms at the 99th
//! percentile.
//!
//! The API runs in this process over PostgreSQL, with `RebacAuthz` behind the decision cache as
//! `serve` wires it (`authz.backend = "pyloros"`). Two callers walk the folder, 100 children per
//! page, several times:
//!
//! - its **owner**, who reads the folder: the parent-readable shortcut, no check per child.
//!   This is the spec's scenario, and its p99 must stay within the budget on every graph.
//! - a **grantee** holding direct `viewer` grants on every other child (relationships and
//!   `share_index` rows, as the sharing use cases write them) and nothing on the folder: every
//!   page is filtered, its candidates are the 500 granted children, one bulk check per 25 of
//!   them (asserted).
//!
//! The graph:
//!
//! - In CI, an instant graph that answers from a precomputed set of decisions: the run then
//!   measures Rustdrive's own share of a page (database reads, the filter, the bulk checks it
//!   sends, serialization), and both callers must stay within the budget. The in-memory model
//!   evaluator is not used: it scans every relationship on every hop and is built for
//!   correctness, not for 2,000 tuples.
//! - With `RUSTDRIVE_TEST_PYLOROS_URL`, `RUSTDRIVE_TEST_PYLOROS_CLIENT_ID`,
//!   `RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET` and `RUSTDRIVE_TEST_MATRIX_USERS` set
//!   (`tests/pyloros/authz_matrix.py` sets them), a live Pyloros co-located with the test. The
//!   owner's budget is asserted; the grantee's latencies are reported, because their cold
//!   pages wait for up to 200 checks on Pyloros (docs/authz.md). The run
//!   deletes the relationships it wrote.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset, unless
//! `RUSTDRIVE_REQUIRE_DATABASE` is set. Its CI step is in `ci.yml` (`test` job).
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rustdrive_application::auth::roles::permissions_for;
use rustdrive_application::auth::{Caller, TenantResolver};
use rustdrive_application::authz::{CachedRebac, RebacAuthz, relationships};
use rustdrive_application::content::ContentKeys;
use rustdrive_application::fakes::{
    FakeAuditLog, FakeAuthenticator, FakeBlobStore, FakeClock, FakeHooks, FakeKms,
};
use rustdrive_application::outbox::{DeliveryTiming, Relationships};
use rustdrive_application::ports::id_gen::UuidV7Ids;
use rustdrive_application::ports::kms::KmsKeyId;
use rustdrive_application::ports::{
    Decision, IdGen, LookupPage, RebacError, RebacPort, ResourcePage,
};
use rustdrive_application::tenancy::TenantRouter;
use rustdrive_application::usecases::tenancy::Provisioner;
use rustdrive_application::{RequestContext, Services, Settings, UnitOfWork};
use rustdrive_auth_pyloros::{PylorosRebac, PylorosRebacConfig};
use rustdrive_domain::{
    Access, BulkCheck, Check, Lookup, NewNode, Node, NodeId, NodeKind, NodeName, ObjectRef, OrgId,
    Relationship, RelationshipBatch, RelationshipOp, Role, Scope, ScopedSubject, ShareRole,
    SubjectId,
};
use rustdrive_http::{ApiState, AppState, router};
use rustdrive_postgres::{Database, DbSettings, PgAuthz, PgRateLimiter, PgUnitOfWork};
use secrecy::SecretString;
use serde_json::Value;
use tower::ServiceExt;

use support::node::TestDatabase;

/// Children of the listed folder.
const CHILDREN: usize = 1_000;
/// Children per page.
const PAGE_SIZE: usize = 100;
/// Candidates per bulk check of the filter (`RebacAuthz`).
const BULK_ITEMS: usize = 25;
/// Walks of the whole folder per caller. A grantee's walk is 5 pages, so 40 give 200 samples and
/// the 99th percentile leaves out the two slowest: one pause of a shared runner is not a failure.
const WALKS: usize = 40;
/// Walks when a real graph answers: its latency is printed, not held to the budget.
const WALKS_REAL_GRAPH: usize = 10;
/// The spec's budget for one page at the 99th percentile.
const BUDGET: Duration = Duration::from_millis(150);

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// A graph that answers instantly from the decisions the test allowed, as a stand-in for an
/// identity provider with no latency of its own. Writes change nothing.
#[derive(Debug, Default)]
struct InstantGraph {
    allowed: Mutex<BTreeSet<(SubjectId, ObjectRef, Access)>>,
    calls: AtomicUsize,
}

impl InstantGraph {
    /// Allows `user` every level up to `level` on each of `objects`.
    fn allow<'a>(
        &self,
        user: &SubjectId,
        objects: impl Iterator<Item = &'a ObjectRef>,
        level: Access,
    ) {
        let mut allowed = self.allowed.lock().unwrap();
        for object in objects {
            for l in Access::ALL.into_iter().filter(|l| *l <= level) {
                allowed.insert((user.clone(), *object, l));
            }
        }
    }

    fn decide(&self, user: &SubjectId, object: ObjectRef, level: Access) -> Decision {
        let key = (user.clone(), object, level);
        if self.allowed.lock().unwrap().contains(&key) {
            Decision::Allowed
        } else {
            Decision::Denied
        }
    }
}

#[async_trait]
impl RebacPort for InstantGraph {
    async fn check(&self, check: &Check) -> Result<Decision, RebacError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.decide(check.user(), check.object(), check.permission()))
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let items = checks.items().iter();
        Ok(items
            .map(|(o, l)| self.decide(checks.user(), *o, *l))
            .collect())
    }

    async fn lookup_resources(
        &self,
        _lookup: &Lookup,
        _page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        Err(RebacError::Rejected(
            "listings never look resources up".into(),
        ))
    }

    async fn write(&self, _batch: &RelationshipBatch) -> Result<(), RebacError> {
        Ok(())
    }
}

/// The graph under test.
#[derive(Clone)]
enum Graph {
    Instant(Arc<InstantGraph>),
    Pyloros {
        port: Arc<PylorosRebac>,
        users: Vec<String>,
    },
}

impl Graph {
    fn from_env() -> Self {
        let (Some(url), Some(users)) = (
            env("RUSTDRIVE_TEST_PYLOROS_URL"),
            env("RUSTDRIVE_TEST_MATRIX_USERS"),
        ) else {
            return Graph::Instant(Arc::default());
        };
        let secret = env("RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET").expect("the client secret");
        let client = env("RUSTDRIVE_TEST_PYLOROS_CLIENT_ID").expect("the client ID");
        let config = PylorosRebacConfig::new(&url, &client, SecretString::from(secret));
        Graph::Pyloros {
            port: Arc::new(PylorosRebac::new(config).expect("an HTTP client")),
            users: users.split(',').map(|u| u.trim().to_owned()).collect(),
        }
    }

    fn port(&self) -> Arc<dyn RebacPort> {
        match self {
            Graph::Instant(graph) => graph.clone(),
            Graph::Pyloros { port, .. } => port.clone(),
        }
    }

    /// The owner's and the grantee's subjects: Pyloros needs real accounts.
    fn subjects(&self) -> (String, String) {
        match self {
            Graph::Instant(_) => ("alice".into(), "bob".into()),
            Graph::Pyloros { users, .. } => (users[0].clone(), users[4].clone()),
        }
    }

    fn calls(&self) -> Option<usize> {
        match self {
            Graph::Instant(graph) => Some(graph.calls.load(Ordering::SeqCst)),
            Graph::Pyloros { .. } => None,
        }
    }
}

/// The folder under test.
struct Seeded {
    drive: rustdrive_domain::Drive,
    root: Node,
    folder: Node,
    children: Vec<Node>,
}

struct Bench {
    services: Services,
    graph: Graph,
    /// What the run wrote to a live graph, deleted at the end.
    written: Vec<Relationship>,
}

impl Bench {
    fn new(db: &Database, graph: Graph) -> Self {
        let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(db));
        // As `wiring::authz` builds it: the decision cache in front of the graph.
        let cached: Arc<dyn RebacPort> =
            Arc::new(CachedRebac::new(graph.port(), Duration::from_secs(5)));
        let kms = Arc::new(FakeKms);
        let services = Services {
            uow: uow.clone(),
            authz: Arc::new(RebacAuthz::new(
                cached.clone(),
                uow.clone(),
                Arc::new(PgAuthz::new(db)),
            )),
            blobs: Arc::new(FakeBlobStore::default()),
            keys: ContentKeys::new(kms.clone()),
            kms,
            audit: Arc::new(FakeAuditLog::default()),
            hooks: Arc::new(FakeHooks::default()),
            clock: Arc::new(FakeClock::default()),
            ids: Arc::new(UuidV7Ids),
            relationships: Relationships::new(cached, uow, DeliveryTiming::default()),
            rate_limiter: Arc::new(PgRateLimiter::new(db)),
            search: Arc::new(rustdrive_postgres::PgSearchIndex::new(db)),
            schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
            routes: rustdrive_application::tenancy::RoutingKeys::local(),
            settings: Settings::default(),
        };
        Self {
            services,
            graph,
            written: Vec::new(),
        }
    }

    async fn sign_in(&self, subject: &str) -> RequestContext {
        let roles = BTreeSet::from([Role::Member]);
        let caller = Caller {
            org: OrgId::new(format!("perf-{}", UuidV7Ids.next())),
            subject: SubjectId::new(subject),
            roles: roles.clone(),
        };
        let provisioner = Provisioner::new(&self.services, KmsKeyId("test-master".into()));
        let tenant = provisioner.resolve(&caller).await.unwrap();
        RequestContext {
            install_permissions: std::collections::BTreeSet::new(),
            tenant,
            subject: SubjectId::new(subject),
            permissions: permissions_for(&roles),
            roles,
            scopes: BTreeSet::from([Scope::Read, Scope::Write]),
            request_id: None,
        }
    }

    /// Seeds `owner`'s folder of [`CHILDREN`] folders.
    async fn seed(&self, owner: &RequestContext) -> Seeded {
        let provisioner = Provisioner::new(&self.services, KmsKeyId("test-master".into()));
        let drive = provisioner
            .ensure_personal_drive(owner.tenant, &owner.subject)
            .await
            .unwrap();
        let mut tx = self.services.uow.begin().await.unwrap();
        let root = tx
            .tree()
            .get(owner.tenant, drive.root)
            .await
            .unwrap()
            .unwrap();
        let folder = self.node(&root, "big");
        tx.tree().insert(&folder).await.unwrap();
        let children: Vec<Node> = (0..CHILDREN)
            .map(|i| self.node(&folder, &format!("c{i:04}")))
            .collect();
        for child in &children {
            tx.tree().insert(child).await.unwrap();
        }
        tx.commit().await.unwrap();
        Seeded {
            drive,
            root,
            folder,
            children,
        }
    }

    /// The access of the scenario: the owner organizes the drive; the grantee reads every
    /// other child through a direct grant.
    async fn grant(
        &mut self,
        db_url: &str,
        seeded: &Seeded,
        owner: &SubjectId,
        grantee: &RequestContext,
    ) {
        let shared: Vec<&Node> = seeded.children.iter().step_by(2).collect();
        index_shares(db_url, grantee, &shared);
        match &self.graph {
            Graph::Instant(graph) => {
                let all = [&seeded.root, &seeded.folder]
                    .into_iter()
                    .chain(&seeded.children);
                let objects: Vec<ObjectRef> = all.map(ObjectRef::node).collect();
                graph.allow(owner, objects.iter(), Access::Manage);
                let objects: Vec<ObjectRef> = shared.iter().map(|n| ObjectRef::node(n)).collect();
                graph.allow(&grantee.subject, objects.iter(), Access::Read);
            }
            Graph::Pyloros { .. } => {
                let user = ScopedSubject::caller(grantee.tenant, grantee.subject.clone());
                let tuples = tuples_of(&seeded.drive, &nodes_of(seeded), &user, &shared);
                self.write(tuples.clone(), RelationshipOp::Write).await;
                self.written = tuples;
            }
        }
    }

    async fn write(&self, tuples: Vec<Relationship>, op: fn(Relationship) -> RelationshipOp) {
        let port = self.graph.port();
        for chunk in tuples.chunks(100) {
            let batch = RelationshipBatch::new(chunk.iter().cloned().map(op).collect()).unwrap();
            port.write(&batch).await.unwrap();
        }
    }

    async fn clean_up(&self) {
        self.write(self.written.clone(), RelationshipOp::Delete)
            .await;
    }

    fn node(&self, parent: &Node, name: &str) -> Node {
        let new = NewNode {
            id: NodeId::from_uuid(self.services.ids.next()),
            kind: NodeKind::Folder,
            name: NodeName::parse(name).unwrap(),
            created_by: SubjectId::new("perf"),
            at: self.services.clock.now(),
        };
        Node::child_of(parent, new, self.services.settings.max_depth).unwrap()
    }
}

fn nodes_of(seeded: &Seeded) -> Vec<&Node> {
    [&seeded.root, &seeded.folder]
        .into_iter()
        .chain(&seeded.children)
        .collect()
}

/// The `share_index` rows of the grants, written with `psql` (the sharing repositories are
/// another stream's).
fn index_shares(db_url: &str, grantee: &RequestContext, shared: &[&Node]) {
    let ids: Vec<String> = shared.iter().map(|n| format!("'{}'", n.id)).collect();
    let sql = format!(
        "INSERT INTO share_index (tenant_id, subject_kind, subject_id, node_id, role, shared_by) \
         SELECT '{}', 'user', '{}', id, 'viewer', 'perf' FROM unnest(ARRAY[{}]::uuid[]) AS id",
        grantee.tenant,
        grantee.subject.as_str(),
        ids.join(",")
    );
    let status = std::process::Command::new("psql")
        .arg(db_url)
        .args(["-q", "-v", "ON_ERROR_STOP=1", "-c", &sql])
        .status()
        .expect("psql runs");
    assert!(status.success(), "psql failed to index the shares");
}

/// The relationships [`Bench::grant`] writes to Pyloros.
fn tuples_of(
    drive: &rustdrive_domain::Drive,
    nodes: &[&Node],
    grantee: &ScopedSubject,
    shared: &[&Node],
) -> Vec<Relationship> {
    let mut tuples = relationships::ownership(drive).unwrap();
    tuples.extend(nodes.iter().map(|n| relationships::parent(n).unwrap()));
    tuples.extend(
        shared
            .iter()
            .map(|c| Relationship::grant(ObjectRef::node(c), ShareRole::Viewer, grantee).unwrap()),
    );
    tuples
}

/// Lists `folder` as `token`, page by page; returns each page's latency and the items seen.
async fn walk(app: &axum::Router, token: &str, folder: NodeId) -> (Vec<Duration>, usize) {
    let mut latencies = Vec::new();
    let mut seen = 0;
    let mut page_token: Option<String> = None;
    loop {
        let resume = page_token
            .as_ref()
            .map(|t| format!("&pageToken={t}"))
            .unwrap_or_default();
        let uri = format!("/v1/files?parentId={folder}&pageSize={PAGE_SIZE}{resume}");
        let req = Request::get(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let started = Instant::now();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = res.into_body().collect().await.unwrap().to_bytes();
        latencies.push(started.elapsed());
        assert_eq!(
            status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&bytes)
        );
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        seen += body["files"].as_array().unwrap().len();
        match body["nextPageToken"].as_str() {
            Some(next) => page_token = Some(next.to_owned()),
            None => return (latencies, seen),
        }
    }
}

/// The `pct`th percentile of `samples` (nearest rank).
fn percentile(samples: &[Duration], pct: usize) -> Duration {
    let mut sorted = samples.to_vec();
    sorted.sort();
    let rank = (pct * sorted.len()).div_ceil(100);
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn app(services: &Services, owner: RequestContext, grantee: RequestContext) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert("owner", owner);
    auth.insert("grantee", grantee);
    router(
        ApiState {
            probes: Vec::new(),
            draining: Arc::new(AtomicBool::new(false)),
            probe_timeout: Duration::from_secs(1),
        },
        AppState {
            auth: Arc::new(auth),
            router: Arc::new(TenantRouter::single(services.clone())),
        },
    )
}

/// Walks the folder [`WALKS`] times ([`WALKS_REAL_GRAPH`] on a real graph) as `token`; returns the page latencies.
async fn measure(bench: &Bench, app: &axum::Router, token: &str, folder: NodeId) -> Vec<Duration> {
    let expected = if token == "owner" {
        CHILDREN
    } else {
        CHILDREN / 2
    };
    let walks = match bench.graph {
        Graph::Instant(_) => WALKS,
        Graph::Pyloros { .. } => WALKS_REAL_GRAPH,
    };
    let mut samples = Vec::new();
    for walk_no in 0..walks {
        let before = bench.graph.calls();
        let (latencies, seen) = walk(app, token, folder).await;
        assert_eq!(seen, expected, "{token} sees every readable child once");
        if let (0, Some(before), Some(after)) = (walk_no, before, bench.graph.calls()) {
            // The first walk is cold: the folder, one bulk check per 25 candidates, and at most
            // one more per page, whose filter resumes inside a batch. Never one check per child.
            let most = 1 + CHILDREN.div_ceil(BULK_ITEMS) + latencies.len();
            assert!(
                after - before <= most,
                "{token}: {} graph calls",
                after - before
            );
        }
        samples.extend(latencies);
    }
    let (p50, p99, max) = (
        percentile(&samples, 50),
        percentile(&samples, 99),
        percentile(&samples, 100),
    );
    eprintln!(
        "{token}: {} pages, p50 {p50:?}, p99 {p99:?}, max {max:?}",
        samples.len()
    );
    samples
}

#[tokio::test(flavor = "multi_thread")]
async fn listing_a_folder_of_1000_children_stays_within_the_budget() {
    let Some(admin_url) = env("RUSTDRIVE_TEST_DATABASE_URL") else {
        assert!(
            env("RUSTDRIVE_REQUIRE_DATABASE").is_none(),
            "RUSTDRIVE_REQUIRE_DATABASE is set but RUSTDRIVE_TEST_DATABASE_URL is not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let database = TestDatabase::new(&admin_url);
    let db_url = database.url.clone();
    let db = Database::connect_lazy(&DbSettings {
        url: db_url.clone(),
        max_connections: 8,
    })
    .unwrap();
    db.migrate().await.unwrap();
    let graph = Graph::from_env();
    let (owner_subject, grantee_subject) = graph.subjects();
    let mut bench = Bench::new(&db, graph);
    let owner = bench.sign_in(&owner_subject).await;
    let grantee = RequestContext {
        subject: SubjectId::new(&grantee_subject),
        ..owner.clone()
    };
    let seeded = bench.seed(&owner).await;
    bench
        .grant(&db_url, &seeded, &owner.subject, &grantee)
        .await;
    let app = app(&bench.services, owner, grantee);

    let owner_pages = measure(&bench, &app, "owner", seeded.folder.id).await;
    let grantee_pages = measure(&bench, &app, "grantee", seeded.folder.id).await;
    bench.clean_up().await;

    let p99 = percentile(&owner_pages, 99);
    assert!(
        p99 < BUDGET,
        "owner: p99 {p99:?} is over the {BUDGET:?} budget"
    );
    if let Graph::Instant(_) = bench.graph {
        let p99 = percentile(&grantee_pages, 99);
        assert!(
            p99 < BUDGET,
            "grantee: p99 {p99:?} is over the {BUDGET:?} budget"
        );
    }
}
