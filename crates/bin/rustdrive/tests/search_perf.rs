//! Task 6.6: the search latency budget (search spec, "Search latency"): on a tenant of
//! 1,000,000 nodes, the first page (50 results) of a metadata-plus-label search answers within
//! 500 ms at the 95th percentile.
//!
//! The API runs in this process over PostgreSQL (`PgSearchIndex`, `PgUnitOfWork`), with
//! `RebacAuthz` behind the decision cache as `serve` wires it. The tenant is seeded with
//! set-based SQL (`INSERT ... SELECT generate_series`): 1,000 folders under one personal drive,
//! the other nodes files spread over them, with a MIME type, a size and a modification time
//! each, a `legal.contract` document on every tenth file and the `finance` label on every
//! twentieth. Two callers run every query of [`QUERIES`] several times:
//!
//! - the **broad** caller owns the drive: their scope is the whole drive, and the graph
//!   confirms every candidate;
//! - the **narrow** caller holds `viewer` grants (`share_index` rows) on 20 folders, about 2%
//!   of the tenant, and the graph confirms only the nodes in them. Their candidates come from
//!   those subtrees alone (decision C8), so they do not exhaust the batch cap on nodes they
//!   cannot read.
//!
//! The graph (decision C11, as in `listing_perf.rs`):
//!
//! - By default, an instant graph that answers from the test's decisions: the run measures
//!   Rustdrive's own share of a search (the scope, the SQL, the bulk checks it sends,
//!   serialization), and both callers must stay within the budget.
//! - With `RUSTDRIVE_TEST_PYLOROS_URL`, `RUSTDRIVE_TEST_PYLOROS_CLIENT_ID`,
//!   `RUSTDRIVE_TEST_PYLOROS_CLIENT_SECRET` and `RUSTDRIVE_TEST_MATRIX_USERS` set
//!   (`tests/pyloros/authz_matrix.py` sets them), a live Pyloros co-located with the test. The
//!   run writes the drive's ownership, a `parent` relationship per node and the narrow caller's
//!   grants, so every check is a real `check/bulk` round trip, and deletes them at the end. Both
//!   callers' budgets are asserted.
//!
//! The decision cache is on in both cases, as in production. Each query's first, cold run is
//! measured with the others: on Pyloros it is the one whose checks miss the cache (100-300 ms
//! for the broad caller on a local Pyloros v0.1.0, docs/ci.md).
//!
//! On Pyloros, the run waits after writing the relationships, before measuring, until one
//! check unrelated to the measured queries answers within [`SETTLED`]: at most [`SETTLE_FOR`],
//! then the test fails as Pyloros unavailable ([`wait_until_settled`]). The check goes to the
//! graph directly, not through the decision cache, and its object has no relationship, so the
//! measured cold runs stay cold. Nothing is retried while measuring.
//!
//! The size is `RUSTDRIVE_SEARCH_PERF_NODES` (at least 10,000). It defaults to 100,000 on the
//! instant graph and to 10,000 on Pyloros, whose graph gets one relationship per node. Seeding
//! the spec's 1,000,000 nodes takes one to two minutes, more than the per-pull-request `test`
//! job can spare, so `ci.yml` runs the default and `nightly.yml` sets 1,000,000 (docs/ci.md).
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset, unless
//! `RUSTDRIVE_REQUIRE_DATABASE` is set. The run drops its database at the end;
//! `RUSTDRIVE_SEARCH_PERF_KEEP=1` keeps it, to `EXPLAIN` the queries.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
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
    Access, BulkCheck, Check, Drive, Lookup, NodeId, ObjectRef, OrgId, Relationship,
    RelationshipBatch, RelationshipOp, Role, Scope, ScopedSubject, ShareRole, SubjectId, TenantId,
};
use rustdrive_http::{ApiState, AppState, router};
use rustdrive_postgres::{
    Database, DbSettings, PgAuthz, PgRateLimiter, PgSearchIndex, PgUnitOfWork,
};
use secrecy::SecretString;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

use support::node::fresh_database;

/// Folders under the drive root; every other node is a file in one of them.
const FOLDERS: usize = 1_000;
/// Folders shared with the narrow caller: every 50th, about 2% of the tenant.
const SHARED_EVERY: usize = 50;
/// Runs of each query per caller after its first, cold run (both are measured).
const RUNS: usize = 5;
/// The spec's budget for a first page at the 95th percentile.
const BUDGET: Duration = Duration::from_millis(500);
/// A settled graph answers the unrelated readiness check within this.
const SETTLED: Duration = Duration::from_millis(200);
/// How long the run waits for a settled graph after writing its relationships.
const SETTLE_FOR: Duration = Duration::from_secs(30);
/// The pause between two readiness checks.
const SETTLE_PAUSE: Duration = Duration::from_millis(250);
/// Nodes seeded without `RUSTDRIVE_SEARCH_PERF_NODES` on the instant graph.
const DEFAULT_NODES: usize = 100_000;
/// Nodes seeded without `RUSTDRIVE_SEARCH_PERF_NODES` on Pyloros: one relationship each.
const PYLOROS_NODES: usize = 10_000;
/// The smallest size every query of [`QUERIES`] finds something at, for both callers.
const MIN_NODES: usize = 10_000;
/// The size the modification times are spread for: smaller tenants space them further apart,
/// so the time-range query selects the same share of the files at every size.
const FULL_SIZE: usize = 1_000_000;

/// The measured queries: the spec's metadata-plus-label search first, then one of each kind
/// of term (metadata equality and range, label, name substring, MIME and size, a time range).
const QUERIES: [&str; 6] = [
    r#"metadata.legal.contract.status = "signed" AND label:finance"#,
    "metadata.legal.contract.value > 50000 AND metadata.legal.contract.party exists",
    "label:finance",
    r#"name ~ "report-12""#,
    r#"mime = "application/pdf" AND size < 1048576"#,
    r#"modified >= "2026-01-01T12:00:00Z" AND name ~ ".png""#,
];

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn nodes_wanted(default: usize) -> usize {
    let nodes = env("RUSTDRIVE_SEARCH_PERF_NODES").map_or(default, |n| n.parse().unwrap());
    assert!(
        nodes >= MIN_NODES,
        "RUSTDRIVE_SEARCH_PERF_NODES is at least {MIN_NODES}"
    );
    nodes
}

/// A graph that answers instantly: the broad caller reads everything, the narrow one the
/// nodes the test lists. Writes change nothing.
#[derive(Debug, Default)]
struct InstantGraph {
    broad: Mutex<Option<SubjectId>>,
    narrow: Mutex<HashSet<Uuid>>,
    calls: AtomicUsize,
}

impl InstantGraph {
    fn decide(&self, user: &SubjectId, object: ObjectRef) -> Decision {
        let broad = self.broad.lock().unwrap().as_ref() == Some(user);
        let narrow = object.ty().is_node() && self.narrow.lock().unwrap().contains(&object.id());
        if broad || narrow {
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
        Ok(self.decide(check.user(), check.object()))
    }

    async fn check_bulk(&self, checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let items = checks.items().iter();
        Ok(items.map(|(o, _)| self.decide(checks.user(), *o)).collect())
    }

    async fn lookup_resources(
        &self,
        _lookup: &Lookup,
        _page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        Err(RebacError::Rejected(
            "search never looks resources up".into(),
        ))
    }

    async fn write(&self, _batch: &RelationshipBatch) -> Result<(), RebacError> {
        Ok(())
    }
}

/// The graph under test.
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

    /// The broad and the narrow caller's subjects: Pyloros needs real accounts.
    fn subjects(&self) -> (String, String) {
        match self {
            Graph::Instant(_) => ("broad-user".into(), "narrow-user".into()),
            Graph::Pyloros { users, .. } => (users[0].clone(), users[4].clone()),
        }
    }

    fn default_nodes(&self) -> usize {
        match self {
            Graph::Instant(_) => DEFAULT_NODES,
            Graph::Pyloros { .. } => PYLOROS_NODES,
        }
    }

    /// Gives the broad caller the drive and the narrow caller the shared folders; returns the
    /// relationships written to a live graph, to delete at the end.
    async fn grant(&self, db_url: &str, seeded: &Seeded, narrow: &SubjectId) -> Vec<Relationship> {
        match self {
            Graph::Instant(graph) => {
                *graph.broad.lock().unwrap() = Some(seeded.owner.clone());
                let readable = seeded.readable.iter().map(|id| id.parse::<Uuid>().unwrap());
                graph.narrow.lock().unwrap().extend(readable);
                Vec::new()
            }
            Graph::Pyloros { port, .. } => {
                let tuples = live_tuples(db_url, &seeded.drive, narrow);
                self.write(&tuples, RelationshipOp::Write).await;
                let stranger =
                    ObjectRef::file(seeded.drive.tenant, NodeId::from_uuid(Uuid::new_v4()));
                let check = Check::new(seeded.drive.tenant, narrow.clone(), Access::Read, stranger);
                let bound = Settle {
                    fast: SETTLED,
                    within: SETTLE_FOR,
                    pause: SETTLE_PAUSE,
                };
                match wait_until_settled(port.as_ref(), &check.unwrap(), bound).await {
                    Ok(waited) => eprintln!("Pyloros settled after {waited:?}"),
                    Err(e) => panic!("{e}"),
                }
                tuples
            }
        }
    }

    async fn write(&self, tuples: &[Relationship], op: fn(Relationship) -> RelationshipOp) {
        let port = self.port();
        for chunk in tuples.chunks(100) {
            let batch = RelationshipBatch::new(chunk.iter().cloned().map(op).collect()).unwrap();
            port.write(&batch).await.unwrap();
        }
    }
}

/// The readiness bound of [`wait_until_settled`].
#[derive(Debug, Clone, Copy)]
struct Settle {
    /// A check answered within this counts as settled.
    fast: Duration,
    /// How long to keep trying.
    within: Duration,
    /// The pause between two checks.
    pause: Duration,
}

/// Repeats `check` on `graph` until it is decided (allowed or denied) within `bound.fast`;
/// returns how long that took. Gives up once `bound.within` has passed, with the last
/// attempt's outcome: a graph that never settles is a real outage and fails the run.
async fn wait_until_settled(
    graph: &dyn RebacPort,
    check: &Check,
    bound: Settle,
) -> Result<Duration, String> {
    let started = Instant::now();
    let mut attempts = 0_u32;
    loop {
        attempts += 1;
        let asked = Instant::now();
        let answer = graph.check(check).await;
        let took = asked.elapsed();
        let last = match answer {
            Ok(Decision::Allowed | Decision::Denied) if took < bound.fast => {
                return Ok(started.elapsed());
            }
            Ok(decision) => format!("{decision:?} in {took:?}"),
            Err(e) => format!("{e} after {took:?}"),
        };
        if started.elapsed() + bound.pause >= bound.within {
            return Err(format!(
                "the authorization graph did not settle within {:?} ({attempts} checks, \
                 none decided within {:?}; last: {last})",
                bound.within, bound.fast
            ));
        }
        tokio::time::sleep(bound.pause).await;
    }
}

/// What the seed made.
struct Seeded {
    drive: Drive,
    /// The broad caller, who owns the drive.
    owner: SubjectId,
    /// The IDs the narrow caller reads.
    readable: HashSet<String>,
}

/// The relationships a live graph needs: the drive's ownership, every node's `parent`, and
/// the narrow caller's `viewer` grants on the shared folders.
fn live_tuples(db_url: &str, drive: &Drive, narrow: &SubjectId) -> Vec<Relationship> {
    let mut tuples = relationships::ownership(drive).unwrap();
    let nodes = psql(
        db_url,
        &format!(
            "SELECT id, kind, coalesce(parent_id::text, '') FROM nodes \
             WHERE tenant_id = '{}' AND drive_id = '{}'",
            drive.tenant, drive.id
        ),
    );
    tuples.extend(nodes.lines().map(|row| parent_tuple(drive, row)));
    let user = ScopedSubject::caller(drive.tenant, narrow.clone());
    let shared = psql(
        db_url,
        &format!(
            "SELECT node_id FROM share_index WHERE tenant_id = '{}' AND subject_id = '{}'",
            drive.tenant,
            narrow.as_str()
        ),
    );
    tuples.extend(shared.lines().map(|id| {
        let folder = ObjectRef::folder(drive.tenant, node_id(id));
        Relationship::grant(folder, ShareRole::Viewer, &user).unwrap()
    }));
    tuples
}

/// The `parent` relationship of one `id|kind|parent_id` row of `drive`'s nodes.
fn parent_tuple(drive: &Drive, row: &str) -> Relationship {
    let mut fields = row.split('|');
    let (id, kind, parent) = (
        fields.next().unwrap(),
        fields.next().unwrap(),
        fields.next().unwrap(),
    );
    let tenant: TenantId = drive.tenant;
    let child = if kind == "folder" {
        ObjectRef::folder(tenant, node_id(id))
    } else {
        ObjectRef::file(tenant, node_id(id))
    };
    let parent = if parent.is_empty() {
        ObjectRef::drive(tenant, drive.id)
    } else {
        ObjectRef::folder(tenant, node_id(parent))
    };
    Relationship::parent(child, parent).unwrap()
}

fn node_id(text: &str) -> NodeId {
    NodeId::from_uuid(text.parse().unwrap())
}

/// Runs `sql` with `psql`; returns its unaligned, tuples-only output.
fn psql(db_url: &str, sql: &str) -> String {
    let out = std::process::Command::new("psql")
        .arg(db_url)
        .args(["-qAt", "-v", "ON_ERROR_STOP=1", "-c", sql])
        .output()
        .expect("psql runs");
    assert!(
        out.status.success(),
        "psql failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn services(db: &Database, graph: Arc<dyn RebacPort>) -> Services {
    let uow: Arc<dyn UnitOfWork> = Arc::new(PgUnitOfWork::new(db));
    let cached: Arc<dyn RebacPort> = Arc::new(CachedRebac::new(graph, Duration::from_secs(5)));
    let kms = Arc::new(FakeKms);
    Services {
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
        search: Arc::new(PgSearchIndex::new(db)),
        schemas: Arc::new(rustdrive_application::metadata_schemas::JsonSchemaValidator::new()),
        routes: rustdrive_application::tenancy::RoutingKeys::local(),
        settings: Settings::default(),
    }
}

async fn sign_in(services: &Services, org: &OrgId, subject: &str) -> RequestContext {
    let roles = BTreeSet::from([Role::Member]);
    let caller = Caller {
        org: org.clone(),
        subject: SubjectId::new(subject),
        roles: roles.clone(),
    };
    let provisioner = Provisioner::new(services, KmsKeyId("test-master".into()));
    let tenant = provisioner.resolve(&caller).await.unwrap();
    RequestContext {
        install_permissions: std::collections::BTreeSet::new(),
        tenant,
        subject: SubjectId::new(subject),
        permissions: permissions_for(&roles),
        roles,
        scopes: BTreeSet::from([Scope::Read]),
        request_id: None,
    }
}

/// Seeds the tenant of `owner` with `nodes` nodes, their documents and labels, and the narrow
/// caller's share rows.
async fn seed(
    services: &Services,
    db_url: &str,
    owner: &RequestContext,
    narrow: &RequestContext,
    nodes: usize,
) -> Seeded {
    let provisioner = Provisioner::new(services, KmsKeyId("test-master".into()));
    let drive = provisioner
        .ensure_personal_drive(owner.tenant, &owner.subject)
        .await
        .unwrap();
    let started = Instant::now();
    let sql = seed_sql(
        &owner.tenant.to_string(),
        &drive.id.to_string(),
        &drive.root.to_string(),
        nodes,
    );
    psql(db_url, &sql);
    let share = format!(
        "INSERT INTO share_index (tenant_id, subject_kind, subject_id, node_id, role, shared_by) \
         SELECT '{t}', 'user', '{who}', md5('folder' || i)::uuid, 'viewer', 'perf' \
         FROM generate_series(0, {last}, {SHARED_EVERY}) AS i",
        t = owner.tenant,
        who = narrow.subject.as_str(),
        last = FOLDERS - 1,
    );
    psql(db_url, &share);
    psql(db_url, "ANALYZE");
    eprintln!("seeded {nodes} nodes in {:?}", started.elapsed());
    let readable = format!(
        "SELECT n.id FROM nodes n JOIN share_index s ON s.tenant_id = n.tenant_id \
         AND (n.id = s.node_id OR n.parent_id = s.node_id) WHERE s.subject_id = '{}'",
        narrow.subject.as_str()
    );
    Seeded {
        drive,
        owner: owner.subject.clone(),
        readable: psql(db_url, &readable).lines().map(str::to_owned).collect(),
    }
}

/// The set-based seed: folders, files, documents, the label and its attachments. IDs are
/// `md5('folder' || i)` and `md5('file' || i)`, paths one hex label per node as the tree
/// repository writes them. Modification times are `step` seconds apart, so they span the same
/// period at every size.
fn seed_sql(tenant: &str, drive: &str, root: &str, nodes: usize) -> String {
    let files = nodes - FOLDERS - 1;
    let step = (FULL_SIZE / nodes).max(1);
    format!(
        "BEGIN;
         CREATE TEMP TABLE root AS SELECT path FROM nodes WHERE tenant_id = '{tenant}' AND id = '{root}';
         INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            created_by, created_at, updated_at)
         SELECT '{tenant}', md5('folder' || i)::uuid, '{drive}', '{root}', 'folder',
                'folder-' || i, (SELECT path FROM root) || text2ltree(md5('folder' || i)), 1,
                'perf', timestamptz '2026-01-01T00:00:00Z', timestamptz '2026-01-01T00:00:00Z'
         FROM generate_series(0, {last_folder}) AS i;
         INSERT INTO nodes (tenant_id, id, drive_id, parent_id, kind, name, path, depth,
                            mime_type, size, created_by, created_at, updated_at)
         SELECT '{tenant}', md5('file' || i)::uuid, '{drive}', md5('folder' || (i % {FOLDERS}))::uuid,
                'file', 'report-' || i || (ARRAY['.pdf', '.docx', '.png', '.txt'])[i % 4 + 1],
                (SELECT path FROM root) || text2ltree(md5('folder' || (i % {FOLDERS})))
                  || text2ltree(md5('file' || i)), 2,
                (ARRAY['application/pdf', 'application/msword', 'image/png', 'text/plain'])[i % 4 + 1],
                (i::bigint * 7919) % 5000000, 'perf',
                timestamptz '2026-01-01T00:00:00Z' + i * {step} * interval '1 second',
                timestamptz '2026-01-01T00:00:00Z' + i * {step} * interval '1 second'
         FROM generate_series(0, {last_file}) AS i;
         INSERT INTO metadata (tenant_id, node_id, namespace, doc, revision, updated_by)
         SELECT '{tenant}', md5('file' || i)::uuid, 'legal.contract',
                jsonb_build_object('status', (ARRAY['draft', 'signed', 'archived'])[i % 3 + 1],
                                   'value', (i::bigint * 7919) % 100000, 'party', 'acme'), 1, 'perf'
         FROM generate_series(0, {last_file}, 10) AS i;
         INSERT INTO labels (tenant_id, id, name, color, created_by)
         VALUES ('{tenant}', md5('label')::uuid, 'finance', '#2e7d32', 'perf');
         INSERT INTO node_labels (tenant_id, node_id, label_id, added_by)
         SELECT '{tenant}', md5('file' || i)::uuid, md5('label')::uuid, 'perf'
         FROM generate_series(0, {last_file}, 20) AS i;
         COMMIT;",
        last_folder = FOLDERS - 1,
        last_file = files - 1,
    )
}

fn app(services: &Services, broad: RequestContext, narrow: RequestContext) -> axum::Router {
    let auth = FakeAuthenticator::default();
    auth.insert("broad", broad);
    auth.insert("narrow", narrow);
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

/// The first page of `q` as `token`: its latency and its result IDs.
async fn first_page(app: &axum::Router, token: &str, q: &str) -> (Duration, Vec<String>) {
    let mut uri = String::from("/v1/files?pageSize=50&fields=id&q=");
    for b in q.bytes() {
        if b.is_ascii_alphanumeric() {
            uri.push(char::from(b));
        } else {
            write!(uri, "%{b:02X}").unwrap();
        }
    }
    let req = Request::get(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let started = Instant::now();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    let elapsed = started.elapsed();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&bytes)
    );
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let ids = body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["id"].as_str().unwrap().to_owned())
        .collect();
    (elapsed, ids)
}

/// Runs every query once cold and [`RUNS`] times more as `token`; returns the latencies, the
/// cold ones included: on Pyloros they are the ones whose checks miss the decision cache.
/// Every result must be readable by the caller (`readable`, or anything for the broad one).
async fn measure(
    app: &axum::Router,
    token: &str,
    readable: Option<&HashSet<String>>,
) -> Vec<Duration> {
    let mut samples = Vec::new();
    for q in QUERIES {
        let (cold, ids) = first_page(app, token, q).await;
        assert!(!ids.is_empty(), "{token}: {q} finds something");
        if let Some(readable) = readable {
            assert!(ids.iter().all(|id| readable.contains(id)), "{token}: {q}");
        }
        let mut latencies = vec![cold];
        for _ in 0..RUNS {
            latencies.push(first_page(app, token, q).await.0);
        }
        eprintln!(
            "{token}: {q}: {} results, cold {cold:?}, warm max {:?}",
            ids.len(),
            latencies[1..].iter().max().unwrap()
        );
        samples.extend(latencies);
    }
    let p95 = percentile(&samples, 95);
    eprintln!(
        "{token}: {} first pages, p50 {:?}, p95 {p95:?}",
        samples.len(),
        percentile(&samples, 50)
    );
    samples
}

/// Drops the run's database: a million nodes take about a gigabyte.
fn drop_database(admin_url: &str, db_url: &str) {
    let (_, name) = db_url.rsplit_once('/').unwrap();
    psql(admin_url, &format!("DROP DATABASE {name} WITH (FORCE)"));
}

/// The `pct`th percentile of `samples` (nearest rank).
fn percentile(samples: &[Duration], pct: usize) -> Duration {
    let mut sorted = samples.to_vec();
    sorted.sort();
    let rank = (pct * sorted.len()).div_ceil(100);
    sorted[rank.clamp(1, sorted.len()) - 1]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_search_page_on_a_large_tenant_stays_within_the_budget() {
    let Some(admin_url) = env("RUSTDRIVE_TEST_DATABASE_URL") else {
        assert!(
            env("RUSTDRIVE_REQUIRE_DATABASE").is_none(),
            "RUSTDRIVE_REQUIRE_DATABASE is set but RUSTDRIVE_TEST_DATABASE_URL is not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL is not set");
        return;
    };
    let graph = Graph::from_env();
    let nodes = nodes_wanted(graph.default_nodes());
    let db_url = fresh_database(&admin_url);
    let db = Database::connect_lazy(&DbSettings {
        url: db_url.clone(),
        max_connections: 8,
    })
    .unwrap();
    db.migrate().await.unwrap();
    let services = services(&db, graph.port());
    let org = OrgId::new(format!("perf-{}", UuidV7Ids.next()));
    let (broad_subject, narrow_subject) = graph.subjects();
    let broad = sign_in(&services, &org, &broad_subject).await;
    let narrow = sign_in(&services, &org, &narrow_subject).await;
    let seeded = seed(&services, &db_url, &broad, &narrow, nodes).await;
    let written = graph.grant(&db_url, &seeded, &narrow.subject).await;
    let app = app(&services, broad, narrow);

    let broad_pages = measure(&app, "broad", None).await;
    let narrow_pages = measure(&app, "narrow", Some(&seeded.readable)).await;

    graph.write(&written, RelationshipOp::Delete).await;
    drop(app);
    drop(services);
    drop(db);
    if env("RUSTDRIVE_SEARCH_PERF_KEEP").is_none() {
        drop_database(&admin_url, &db_url);
    } else {
        eprintln!("kept {db_url}");
    }
    for (who, samples) in [("broad", broad_pages), ("narrow", narrow_pages)] {
        let p95 = percentile(&samples, 95);
        assert!(
            p95 < BUDGET,
            "{who}: p95 {p95:?} is over the {BUDGET:?} budget"
        );
    }
}

/// A graph whose `check` answers from a script: the `n`th call takes the `n`th step's delay and
/// answer, and the last step repeats.
#[derive(Debug)]
struct ScriptedGraph {
    script: Vec<(Duration, Result<Decision, RebacError>)>,
    calls: AtomicUsize,
}

impl ScriptedGraph {
    fn new(script: Vec<(u64, Result<Decision, RebacError>)>) -> Self {
        let script = script.into_iter();
        Self {
            script: script
                .map(|(ms, a)| (Duration::from_millis(ms), a))
                .collect(),
            calls: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl RebacPort for ScriptedGraph {
    async fn check(&self, _check: &Check) -> Result<Decision, RebacError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        let (delay, answer) = self.script[call.min(self.script.len() - 1)].clone();
        tokio::time::sleep(delay).await;
        answer
    }

    async fn check_bulk(&self, _checks: &BulkCheck) -> Result<Vec<Decision>, RebacError> {
        Err(RebacError::Rejected("the readiness wait checks one".into()))
    }

    async fn lookup_resources(
        &self,
        _lookup: &Lookup,
        _page: &LookupPage,
    ) -> Result<ResourcePage, RebacError> {
        Err(RebacError::Rejected("the readiness wait checks one".into()))
    }

    async fn write(&self, _batch: &RelationshipBatch) -> Result<(), RebacError> {
        Ok(())
    }
}

/// The readiness check of the tests below and their bound: settled under 40 ms, tried for
/// 400 ms, 10 ms apart.
fn readiness() -> (Check, Settle) {
    let tenant = TenantId::from_uuid(Uuid::new_v4());
    let object = ObjectRef::file(tenant, NodeId::from_uuid(Uuid::new_v4()));
    let check = Check::new(tenant, SubjectId::new("narrow-user"), Access::Read, object);
    let bound = Settle {
        fast: Duration::from_millis(40),
        within: Duration::from_millis(400),
        pause: Duration::from_millis(10),
    };
    (check.unwrap(), bound)
}

fn unavailable() -> Result<Decision, RebacError> {
    Err(RebacError::Unavailable("Pyloros answered 503".into()))
}

#[tokio::test]
async fn the_readiness_wait_returns_once_a_check_is_decided_quickly() {
    let graph = ScriptedGraph::new(vec![
        (0, unavailable()),
        (80, Ok(Decision::Denied)),
        (0, Ok(Decision::Denied)),
    ]);
    let (check, bound) = readiness();
    let waited = wait_until_settled(&graph, &check, bound).await.unwrap();
    assert_eq!(graph.calls.load(Ordering::SeqCst), 3);
    assert!(waited < bound.within, "{waited:?}");
}

#[tokio::test]
async fn the_readiness_wait_gives_up_after_its_bound_on_a_slow_graph() {
    let graph = ScriptedGraph::new(vec![(80, Ok(Decision::Allowed))]);
    let (check, bound) = readiness();
    let started = Instant::now();
    let err = wait_until_settled(&graph, &check, bound).await.unwrap_err();
    assert!(err.contains("did not settle within 400ms"), "{err}");
    assert!(err.contains("last: Allowed in"), "{err}");
    assert!(started.elapsed() < bound.within + Duration::from_millis(200));
}

#[tokio::test]
async fn the_readiness_wait_gives_up_on_a_graph_that_stays_unavailable_or_undecided() {
    for answer in [unavailable(), Ok(Decision::Undetermined)] {
        let graph = ScriptedGraph::new(vec![(0, answer)]);
        let (check, bound) = readiness();
        let err = wait_until_settled(&graph, &check, bound).await.unwrap_err();
        assert!(err.contains("did not settle"), "{err}");
        assert!(
            graph.calls.load(Ordering::SeqCst) > 1,
            "it retried before giving up"
        );
    }
}
