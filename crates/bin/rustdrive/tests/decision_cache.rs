//! Task 2.5: revocations reach the decision cache of every node (decisions B4, B7).
//!
//! Two nodes share one Postgres database, each with its own pool, its own `LISTEN` connection
//! and its own `CachedRebac`, wired as `serve` wires them: commits publish on the bus and a
//! `CacheInvalidator` follows it. They share one graph, as API nodes share Pyloros; the graph
//! is the in-memory evaluator so the test runs without Pyloros. A revocation is what the
//! sharing use case does: commit `permission.removed`, then deliver the relationship delete
//! through the writing node's cache.
//!
//! Both nodes run in this test process. Still open (tasks.md 2.5): the same scenario with two
//! `rustdrive serve` processes once W2-AUTHZ puts the cache in the request path, and a variant
//! over the Pyloros `RebacPort` once W2-REBAC ships it.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset. Each test's database
//! is dropped at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustdrive_application::authz::{CacheInvalidator, CachedRebac};
use rustdrive_application::fakes::FakeRebac;
use rustdrive_application::ports::{Decision, RebacPort};
use rustdrive_application::{Tx, UnitOfWork};
use rustdrive_domain::{
    Access, Check, EventKind, NewEvent, NodeId, ObjectRef, Relationship, RelationshipBatch,
    RelationshipOp, ScopedSubject, ShareRole, SubjectId, TenantId,
};
use rustdrive_postgres::{Database, DbSettings, PgEventBus, PgUnitOfWork};
use uuid::Uuid;

use support::node::fresh_database;

const TENANT: TenantId = TenantId::from_uuid(Uuid::from_u128(0x7E));
/// Another tenant of the same deployment.
const OTHER: TenantId = TenantId::from_uuid(Uuid::from_u128(0x7F));
/// The quiet period after a clear from the bus (`write_timeout_ms` plus the lease margin).
const QUIET: Duration = Duration::from_secs(2);
/// How long a starting node's first read may take after its `LISTEN` is visible.
const STARTUP_MARGIN: Duration = Duration::from_millis(500);
/// The bound task 2.5 sets for another node.
const DEADLINE: Duration = Duration::from_secs(2);

fn file() -> ObjectRef {
    ObjectRef::file(TENANT, NodeId::from_uuid(Uuid::from_u128(1)))
}

fn read() -> Check {
    Check::new(TENANT, SubjectId::new("bob"), Access::Read, file()).unwrap()
}

fn viewer(op: fn(Relationship) -> RelationshipOp) -> RelationshipBatch {
    let bob = ScopedSubject::caller(TENANT, SubjectId::new("bob"));
    let grant = Relationship::grant(file(), ShareRole::Viewer, &bob).unwrap();
    RelationshipBatch::new(vec![op(grant)]).unwrap()
}

/// One API node.
struct ApiNode {
    uow: PgUnitOfWork,
    cache: CachedRebac,
    follower: tokio::task::JoinHandle<()>,
    /// What the invalidator reported.
    errors: Arc<Mutex<Vec<String>>>,
}

impl Drop for ApiNode {
    fn drop(&mut self) {
        self.follower.abort();
    }
}

impl ApiNode {
    /// Starts a node and waits until it follows the bus. `listening` counts the database's
    /// `LISTEN` connections once this node's is up (the nodes started before it, plus one).
    async fn start(url: &str, graph: Arc<dyn RebacPort>, listening: usize) -> Self {
        let db = Database::connect_lazy(&DbSettings {
            url: url.to_owned(),
            max_connections: 4,
        })
        .unwrap();
        let bus = Arc::new(PgEventBus::new(&db));
        let uow = PgUnitOfWork::new(&db).with_bus(bus.clone());
        let cache = CachedRebac::new(graph, Duration::from_secs(60));
        let invalidator = CacheInvalidator::new(cache.clone(), Arc::new(uow.clone()), QUIET);
        let errors = Arc::new(Mutex::new(Vec::new()));
        let report = errors.clone();
        let follower = tokio::spawn(invalidator.run(bus, move |err| {
            report.lock().unwrap().push(err.to_string());
        }));
        let node = Self {
            uow,
            cache,
            follower,
            errors,
        };
        node.wait_until_listening(url, listening).await;
        // The first read, right after the LISTEN, clears the cache and starts a quiet period;
        // let it pass, with a margin for the read itself.
        tokio::time::sleep(QUIET + STARTUP_MARGIN).await;
        node
    }

    async fn wait_until_listening(&self, url: &str, count: usize) {
        let listening = async {
            while listeners(url) < count {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), listening)
            .await
            .expect("the node follows the bus");
    }

    /// Fails unless the invalidator reported nothing and is still running.
    fn assert_healthy(&self) {
        assert!(!self.follower.is_finished(), "the invalidator stopped");
        let errors = self.errors.lock().unwrap();
        assert!(errors.is_empty(), "invalidator errors: {errors:?}");
    }

    async fn decision(&self) -> Decision {
        self.cache.check(&read()).await.unwrap()
    }

    /// Asks twice and checks the second answer came from the cache.
    async fn cached_allow(&self, graph: &FakeRebac) {
        assert_eq!(self.decision().await, Decision::Allowed);
        let calls = graph.calls();
        assert_eq!(self.decision().await, Decision::Allowed);
        assert_eq!(graph.calls(), calls, "served from the cache");
    }

    /// Appends an event of `tenant` in a transaction left open.
    async fn open_writer(&self, tenant: TenantId, kind: EventKind) -> Box<dyn Tx> {
        let mut tx = self.uow.begin().await.unwrap();
        let event = NewEvent::new(tenant, kind, None);
        tx.events().append(&event).await.unwrap();
        tx
    }

    async fn commit_event(&self, tenant: TenantId, kind: EventKind) {
        self.open_writer(tenant, kind).await.commit().await.unwrap();
    }

    async fn deliver(&self, batch: &RelationshipBatch) {
        self.cache.write(batch).await.unwrap();
    }

    async fn revoke(&self) {
        self.commit_event(TENANT, EventKind::PermissionRemoved)
            .await;
        self.deliver(&viewer(RelationshipOp::Delete)).await;
    }

    /// How long until this node answers `Denied`.
    async fn time_to_denial(&self, since: Instant) -> Duration {
        while self.decision().await != Decision::Denied {
            assert!(since.elapsed() < DEADLINE * 3, "never denied");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        since.elapsed()
    }
}

/// Runs one statement and returns its unaligned output.
fn psql(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-qtAc", sql])
        .output()
        .expect("psql is needed");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// Selects the backends of the database's `LISTEN` connections.
const LISTENERS: &str = "FROM pg_stat_activity WHERE datname = current_database() \
                         AND pid <> pg_backend_pid() AND query LIKE '%LISTEN%rustdrive_events%'";

fn listeners(url: &str) -> usize {
    psql(url, &format!("SELECT count(*) {LISTENERS}"))
        .parse()
        .unwrap()
}

/// A test's database, dropped (with its connections) when the test ends.
struct TestDb {
    admin_url: String,
    url: String,
}

impl Drop for TestDb {
    fn drop(&mut self) {
        let (_, name) = self.url.rsplit_once('/').unwrap();
        // `name` comes from `fresh_database`: a fixed prefix plus digits and underscores.
        psql(
            &self.admin_url,
            &format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"),
        );
    }
}

fn insert_tenant(url: &str, tenant: TenantId, short_id: &str) {
    psql(
        url,
        &format!(
            "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, \
             convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped) \
             VALUES ('{}', 'org-{short_id}', 'Org', '{short_id}', 'k', '\\x00', '\\x00', '\\x00')",
            tenant.as_uuid()
        ),
    );
}

/// A migrated database with two tenants, and a graph where bob may read the file.
async fn setup() -> Option<(TestDb, Arc<FakeRebac>)> {
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return None;
    };
    let url = fresh_database(&admin_url);
    let test = TestDb { admin_url, url };
    let db = Database::connect_lazy(&DbSettings {
        url: test.url.clone(),
        max_connections: 1,
    })
    .unwrap();
    db.migrate().await.unwrap();
    insert_tenant(&test.url, TENANT, "cache");
    insert_tenant(&test.url, OTHER, "other");
    let graph = Arc::new(FakeRebac::default());
    graph.write(&viewer(RelationshipOp::Write)).await.unwrap();
    Some((test, graph))
}

/// Starts the nodes one after the other: a node waiting for "a listener" could otherwise see
/// the other node's and start its checks inside its own startup quiet period.
async fn two_nodes(url: &str, graph: &Arc<FakeRebac>) -> (ApiNode, ApiNode) {
    let a = ApiNode::start(url, graph.clone(), 1).await;
    let b = ApiNode::start(url, graph.clone(), 2).await;
    (a, b)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_on_the_same_node_is_denied_at_once() {
    let Some((test, graph)) = setup().await else {
        return;
    };
    let node = ApiNode::start(&test.url, graph.clone(), 1).await;
    node.cached_allow(&graph).await;
    node.revoke().await;
    assert_eq!(node.decision().await, Decision::Denied, "no wait");
    node.assert_healthy();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_on_another_node_is_denied_within_two_seconds() {
    let Some((test, graph)) = setup().await else {
        return;
    };
    let (a, b) = two_nodes(&test.url, &graph).await;
    b.cached_allow(&graph).await;

    let revoked = Instant::now();
    a.revoke().await;
    let took = b.time_to_denial(revoked).await;
    eprintln!("denied on the other node after {took:?}");
    assert!(took < DEADLINE, "denied after {took:?}");
    a.assert_healthy();
    b.assert_healthy();
}

/// The event commits before the outbox delivers to the graph. A check on another node in
/// between still sees the grant, but that answer must not outlive the delivery.
#[tokio::test(flavor = "multi_thread")]
async fn an_allow_read_before_the_delivery_is_not_cached() {
    let Some((test, graph)) = setup().await else {
        return;
    };
    let (a, b) = two_nodes(&test.url, &graph).await;
    b.cached_allow(&graph).await;

    a.commit_event(TENANT, EventKind::PermissionRemoved).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(b.decision().await, Decision::Allowed, "not delivered yet");
    a.deliver(&viewer(RelationshipOp::Delete)).await;
    assert_eq!(
        b.decision().await,
        Decision::Denied,
        "the early allow was not stored"
    );
    a.assert_healthy();
    b.assert_healthy();
}

/// A wake-up lost while the listener reconnects is made up by the resync's re-read.
#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_during_a_reconnect_is_still_denied() {
    let Some((test, graph)) = setup().await else {
        return;
    };
    let (a, b) = two_nodes(&test.url, &graph).await;
    b.cached_allow(&graph).await;

    // Drop both listeners: b's is what matters; a only publishes.
    psql(
        &test.url,
        &format!("SELECT pg_terminate_backend(pid) {LISTENERS}"),
    );
    let revoked = Instant::now();
    a.revoke().await;
    let took = b.time_to_denial(revoked).await;
    eprintln!("denied on the other node after {took:?}");
    assert!(took < DEADLINE, "denied after {took:?}");
    b.assert_healthy();
}

/// Another tenant's revocation leaves this tenant's decisions cached on the other node.
#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_in_another_tenant_keeps_this_tenant_cached() {
    let Some((test, graph)) = setup().await else {
        return;
    };
    let (a, b) = two_nodes(&test.url, &graph).await;
    b.cached_allow(&graph).await;

    a.commit_event(OTHER, EventKind::PermissionRemoved).await;
    // Wake-ups take tens of milliseconds (the test above).
    tokio::time::sleep(Duration::from_millis(500)).await;
    b.cached_allow(&graph).await;
    let calls = graph.calls();
    b.decision().await;
    assert_eq!(graph.calls(), calls, "still served from the cache");

    // The same follower does clear this tenant on its own events.
    a.commit_event(TENANT, EventKind::FileMoved).await;
    let since = Instant::now();
    while graph.calls() == calls {
        assert!(since.elapsed() < DEADLINE, "never cleared");
        b.decision().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    a.assert_healthy();
    b.assert_healthy();
}

/// A writer left open in any tenant must not hold the other node's denial past the bound:
/// the invalidator stops waiting for the watermark and clears every tenant.
#[tokio::test(flavor = "multi_thread")]
async fn an_open_writer_does_not_delay_the_denial() {
    let Some((test, graph)) = setup().await else {
        return;
    };
    let (a, b) = two_nodes(&test.url, &graph).await;
    b.cached_allow(&graph).await;

    let open = a.open_writer(OTHER, EventKind::FileRenamed).await;
    let revoked = Instant::now();
    a.revoke().await;
    let took = b.time_to_denial(revoked).await;
    eprintln!("denied on the other node after {took:?}");
    assert!(took < DEADLINE / 2, "denied after {took:?}");
    open.rollback().await.unwrap();
    let errors = b.errors.lock().unwrap().clone();
    assert!(
        errors.iter().any(|e| e.contains("busy")),
        "the wait was cut short: {errors:?}"
    );
}
