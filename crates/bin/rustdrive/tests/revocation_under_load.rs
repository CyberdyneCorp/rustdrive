//! Phase 7, task 1.6 (decision S6): the shipped decision-cache invalidator across API nodes under
//! load. Two `rustdrive serve --role api` processes share one database and a live Pyloros. While
//! listing load runs on both (the owner listing her folders, the grantee listing the folder
//! shared with him), the owner revokes the grant through the first node; the second node, whose
//! decision cache holds the grantee's access, refuses him within 2 s. The load meets no 5xx and
//! no failed request meanwhile.
//!
//! Needs `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`), `RUSTDRIVE_CONFORMANCE_ENDPOINT` and a
//! Pyloros with the Rustdrive model, its service client and two accounts
//! (`RUSTDRIVE_TEST_PYLOROS_URL`, `_CLIENT_ID`, `_CLIENT_SECRET`, `_USERS`, `_ORG`):
//!
//! ```text
//! python3 tests/pyloros/rebac_contract.py --package rustdrive --test revocation_under_load
//! ```
//!
//! Skipped when any is unset, unless `RUSTDRIVE_REQUIRE_PYLOROS` is set. The test deletes its
//! folders at the end; the two personal drives' tuples stay in the graph.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind, ListFilesQuery};
use rustdrive_client::types::sharing::{CreatePermissionRequest, ShareRole, Subject, SubjectType};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

/// How soon the other node must refuse a revoked grant (tasks 1.6, phase-2 2.5).
const DEADLINE: Duration = Duration::from_secs(2);
/// `authz.pyloros.write_timeout_ms` of the nodes; a cache clear is followed by this plus one
/// second of uncached checks.
const WRITE_TIMEOUT_MS: u64 = 2000;
/// Listing loops per node and user.
const LOOPS: usize = 4;

/// The live Pyloros `tests/pyloros/rebac_contract.py` names.
struct LivePyloros {
    url: String,
    client_id: String,
    client_secret: String,
    users: Vec<String>,
    org: String,
}

impl LivePyloros {
    fn from_env() -> Option<Self> {
        let var = |name: &str| std::env::var(format!("RUSTDRIVE_TEST_PYLOROS_{name}")).ok();
        let found = (|| {
            Some(Self {
                url: var("URL")?,
                client_id: var("CLIENT_ID")?,
                client_secret: var("CLIENT_SECRET")?,
                users: var("USERS")?.split(',').map(str::to_owned).collect(),
                org: var("ORG")?,
            })
        })();
        if found.is_none() {
            assert!(
                std::env::var_os("RUSTDRIVE_REQUIRE_PYLOROS").is_none(),
                "RUSTDRIVE_REQUIRE_PYLOROS is set but RUSTDRIVE_TEST_PYLOROS_* are not"
            );
            eprintln!("skipping: RUSTDRIVE_TEST_PYLOROS_* unset (tests/pyloros/rebac_contract.py)");
        }
        found
    }

    fn configure(&self, cluster: &mut Cluster) {
        cluster.set("RUSTDRIVE_AUTHZ__BACKEND", "pyloros");
        cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__URL", &self.url);
        cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID", &self.client_id);
        cluster.set(
            "RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET",
            &self.client_secret,
        );
        cluster.set(
            "RUSTDRIVE_AUTHZ__PYLOROS__WRITE_TIMEOUT_MS",
            &WRITE_TIMEOUT_MS.to_string(),
        );
        cluster.set("RUSTDRIVE_AUTHZ__CACHE_TTL_SECONDS", "60");
    }
}

fn services() -> Option<(String, String)> {
    let found = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    );
    if let (Ok(db), Ok(s3)) = found {
        return Some((db, s3));
    }
    assert!(
        std::env::var_os("RUSTDRIVE_REQUIRE_PYLOROS").is_none(),
        "RUSTDRIVE_REQUIRE_PYLOROS is set but RUSTDRIVE_TEST_DATABASE_URL or \
         RUSTDRIVE_CONFORMANCE_ENDPOINT is not"
    );
    eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
    None
}

fn folder(name: &str, parent_id: Uuid) -> CreateFileRequest {
    CreateFileRequest {
        name: name.into(),
        parent_id,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    }
}

async fn personal_root(client: &Client) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("a personal drive")
        .root_id
}

fn children(parent: Uuid) -> ListFilesQuery {
    ListFilesQuery {
        parent_id: Some(parent),
        ..ListFilesQuery::default()
    }
}

/// What the listing load saw.
#[derive(Debug, Default)]
struct Tally {
    requests: AtomicU64,
    /// 5xx answers and requests that got no answer.
    failures: AtomicU64,
}

/// Lists `parent` through `client` until `stop`. The grantee's loops expect 200 until the grant
/// is revoked, then 404; neither counts as a failure, only 5xx and transport errors do.
async fn list_until(client: Client, parent: Uuid, stop: Arc<AtomicBool>, tally: Arc<Tally>) {
    while !stop.load(Ordering::Relaxed) {
        let failed = match client.list_files(&children(parent)).await {
            Ok(_) => false,
            Err(err) => err.status().is_none_or(|s| s >= 500),
        };
        tally.requests.fetch_add(1, Ordering::Relaxed);
        if failed {
            tally.failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Lists `shared` as the grantee until the answer is 404, at most [`DEADLINE`].
async fn refused_within(client: &Client, shared: Uuid) -> Duration {
    let start = Instant::now();
    loop {
        match client.list_files(&children(shared)).await {
            Err(err) if err.status() == Some(404) => return start.elapsed(),
            Err(err) => assert!(err.status().is_some_and(|s| s < 500), "{err:?}"),
            Ok(_) => {}
        }
        assert!(
            start.elapsed() < DEADLINE,
            "still readable after {DEADLINE:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_on_one_node_is_refused_by_another_within_two_seconds_under_load() {
    let Some(pyloros) = LivePyloros::from_env() else {
        return;
    };
    let Some((admin_url, s3)) = services() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    pyloros.configure(&mut cluster);
    let (b, a) = (cluster.start("api").await, cluster.start("api").await);
    let (alice, bob) = (&pyloros.users[0], &pyloros.users[1]);
    let token = |who: &str| issuer.member_token(who, &pyloros.org, Duration::from_secs(600));
    let client = |node: &support::node::Node, who: &str| {
        Client::new(&node.url()).unwrap().with_token(token(who))
    };

    personal_root(&client(&a, bob)).await;
    let root = personal_root(&client(&b, alice)).await;
    let shared = client(&b, alice)
        .create_file(&folder("shared", root), None)
        .await
        .unwrap()
        .id;
    for i in 0..20 {
        let name = format!("child-{i:02}");
        client(&b, alice)
            .create_file(&folder(&name, shared), None)
            .await
            .unwrap();
    }
    let grant = CreatePermissionRequest {
        subject: Subject {
            kind: SubjectType::User,
            id: bob.clone(),
        },
        role: ShareRole::Viewer,
    };
    let permission = client(&b, alice)
        .create_permission(shared, &grant)
        .await
        .unwrap();
    // Past the quiet period the grant started, node A caches Bob's access.
    tokio::time::sleep(Duration::from_millis(WRITE_TIMEOUT_MS) + Duration::from_secs(2)).await;
    client(&a, bob).list_files(&children(shared)).await.unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let tally = Arc::new(Tally::default());
    let mut load = Vec::new();
    for node in [&a, &b] {
        for _ in 0..LOOPS {
            for (who, parent) in [(alice, root), (alice, shared), (bob, shared)] {
                let task = list_until(client(node, who), parent, stop.clone(), tally.clone());
                load.push(tokio::spawn(task));
            }
        }
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    client(&a, bob).list_files(&children(shared)).await.unwrap();

    client(&b, alice)
        .delete_permission(shared, permission.id)
        .await
        .unwrap();
    let took = refused_within(&client(&a, bob), shared).await;
    eprintln!("node A refused the revoked grant after {took:?} under load");

    tokio::time::sleep(Duration::from_secs(2)).await;
    stop.store(true, Ordering::Relaxed);
    for task in load {
        task.await.unwrap();
    }
    let (requests, failures) = (
        tally.requests.load(Ordering::Relaxed),
        tally.failures.load(Ordering::Relaxed),
    );
    eprintln!("listing load: {requests} requests, {failures} failed");
    assert!(requests > 100, "the load ran: {requests} requests");
    assert_eq!(failures, 0, "no 5xx and no unanswered request under load");

    // Leave the shared dev graph as clean as the API allows.
    client(&b, alice).delete_file(shared).await.unwrap();
}
