//! Task 2.5: revocations reach the decision cache of every node (decisions B4, B7).
//!
//! Two nodes share one Postgres database, each with its own pool, its own `LISTEN` connection
//! and its own `CachedRebac`, wired as `serve` wires them: commits publish on the bus and a
//! `CacheInvalidator` follows it. They share one graph, as API nodes share Pyloros; the graph
//! is the in-memory evaluator so the test runs without Pyloros. A revocation is what the
//! sharing use case does: commit `permission.removed`, then deliver the relationship delete
//! through the writing node's cache.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`); skipped when unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_application::UnitOfWork;
use rustdrive_application::authz::{CacheInvalidator, CachedRebac};
use rustdrive_application::fakes::FakeRebac;
use rustdrive_application::ports::{Decision, RebacPort};
use rustdrive_domain::{
    Access, Check, EventKind, NewEvent, NodeId, ObjectRef, Relationship, RelationshipBatch,
    RelationshipOp, ScopedSubject, ShareRole, SubjectId, TenantId,
};
use rustdrive_postgres::{Database, DbSettings, PgEventBus, PgUnitOfWork};
use uuid::Uuid;

use support::node::fresh_database;

const TENANT: TenantId = TenantId::from_uuid(Uuid::from_u128(0x7E));
/// The outbox's delivery window (`authz.pyloros.write_timeout_ms`).
const QUIET: Duration = Duration::from_secs(2);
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
}

impl Drop for ApiNode {
    fn drop(&mut self) {
        self.follower.abort();
    }
}

impl ApiNode {
    /// Starts a node and waits until it follows the bus.
    async fn start(url: &str, graph: Arc<dyn RebacPort>) -> Self {
        let db = Database::connect_lazy(&DbSettings {
            url: url.to_owned(),
            max_connections: 4,
        })
        .unwrap();
        let bus = Arc::new(PgEventBus::new(&db));
        let uow = PgUnitOfWork::new(&db).with_bus(bus.clone());
        let cache = CachedRebac::new(graph, Duration::from_secs(60));
        let invalidator = CacheInvalidator::new(cache.clone(), Arc::new(uow.clone()), QUIET);
        let follower = tokio::spawn(invalidator.run(bus, |err| panic!("{err}")));
        let node = Self {
            uow,
            cache,
            follower,
        };
        node.wait_until_listening(url).await;
        // The first read clears the cache and starts a quiet period; let it pass.
        tokio::time::sleep(QUIET).await;
        node
    }

    async fn wait_until_listening(&self, url: &str) {
        let listening = async {
            while listeners(url) == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), listening)
            .await
            .expect("the node follows the bus");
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

    async fn commit_revocation_event(&self) {
        let mut tx = self.uow.begin().await.unwrap();
        let event = NewEvent::new(TENANT, EventKind::PermissionRemoved, None);
        tx.events().append(&event).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn deliver(&self, batch: &RelationshipBatch) {
        self.cache.write(batch).await.unwrap();
    }

    async fn revoke(&self) {
        self.commit_revocation_event().await;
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

/// A migrated database with the tenant, and a graph where bob may read the file.
async fn setup() -> Option<(String, Arc<FakeRebac>)> {
    let Ok(admin_url) = std::env::var("RUSTDRIVE_TEST_DATABASE_URL") else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL unset");
        return None;
    };
    let url = fresh_database(&admin_url);
    let db = Database::connect_lazy(&DbSettings {
        url: url.clone(),
        max_connections: 1,
    })
    .unwrap();
    db.migrate().await.unwrap();
    psql(
        &url,
        &format!(
            "INSERT INTO tenants (id, org_id, name, short_id, kms_key_id, \
             convergence_secret_wrapped, locator_secret_wrapped, object_secret_wrapped) \
             VALUES ('{}', 'org-cache', 'Org', 'cache', 'k', '\\x00', '\\x00', '\\x00')",
            TENANT.as_uuid()
        ),
    );
    let graph = Arc::new(FakeRebac::default());
    graph.write(&viewer(RelationshipOp::Write)).await.unwrap();
    Some((url, graph))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_on_the_same_node_is_denied_at_once() {
    let Some((url, graph)) = setup().await else {
        return;
    };
    let node = ApiNode::start(&url, graph.clone()).await;
    node.cached_allow(&graph).await;
    node.revoke().await;
    assert_eq!(node.decision().await, Decision::Denied, "no wait");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_on_another_node_is_denied_within_two_seconds() {
    let Some((url, graph)) = setup().await else {
        return;
    };
    let (a, b) = tokio::join!(
        ApiNode::start(&url, graph.clone()),
        ApiNode::start(&url, graph.clone())
    );
    b.cached_allow(&graph).await;

    let revoked = Instant::now();
    a.revoke().await;
    let took = b.time_to_denial(revoked).await;
    eprintln!("denied on the other node after {took:?}");
    assert!(took < DEADLINE, "denied after {took:?}");
}

/// The event commits before the outbox delivers to the graph. A check on another node in
/// between still sees the grant, but that answer must not outlive the delivery.
#[tokio::test(flavor = "multi_thread")]
async fn an_allow_read_before_the_delivery_is_not_cached() {
    let Some((url, graph)) = setup().await else {
        return;
    };
    let (a, b) = tokio::join!(
        ApiNode::start(&url, graph.clone()),
        ApiNode::start(&url, graph.clone())
    );
    b.cached_allow(&graph).await;

    a.commit_revocation_event().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(b.decision().await, Decision::Allowed, "not delivered yet");
    a.deliver(&viewer(RelationshipOp::Delete)).await;
    assert_eq!(
        b.decision().await,
        Decision::Denied,
        "the early allow was not stored"
    );
}

/// A wake-up lost while the listener reconnects is made up by the resync's re-read.
#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_during_a_reconnect_is_still_denied() {
    let Some((url, graph)) = setup().await else {
        return;
    };
    let (a, b) = tokio::join!(
        ApiNode::start(&url, graph.clone()),
        ApiNode::start(&url, graph.clone())
    );
    b.cached_allow(&graph).await;

    // Drop both listeners: b's is what matters; a only publishes.
    psql(
        &url,
        &format!("SELECT pg_terminate_backend(pid) {LISTENERS}"),
    );
    let revoked = Instant::now();
    a.revoke().await;
    let took = b.time_to_denial(revoked).await;
    eprintln!("denied on the other node after {took:?}");
    assert!(took < DEADLINE, "denied after {took:?}");
}
