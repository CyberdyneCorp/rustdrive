//! Sharing through real `rustdrive serve` processes with `authz.backend = "pyloros"`.
//!
//! - A Pyloros that does not answer makes authorized requests 503, never 404 or 200: an
//!   undetermined decision is neither a denial nor an allow (decision A15). Needs
//!   `RUSTDRIVE_TEST_DATABASE_URL` (and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3
//!   store with the dev credentials); skipped when either is unset, unless
//!   `RUSTDRIVE_REQUIRE_DATABASE`, `RUSTDRIVE_REQUIRE_CONFORMANCE` or `RUSTDRIVE_REQUIRE_PYLOROS`
//!   is set, which makes a missing one a failure.
//! - Task 2.5 over live Pyloros: two API nodes on one database, a grant and a revocation made on
//!   the first, and the grantee reading through the second, whose decision cache must drop the
//!   revoked access within 2 s. Also needs a Pyloros with the Rustdrive model, its service
//!   client and two real accounts (`RUSTDRIVE_TEST_PYLOROS_URL`, `_CLIENT_ID`,
//!   `_CLIENT_SECRET`, `_USERS`, `_ORG`; `tests/pyloros/rebac_contract.py --test sharing_nodes`
//!   creates the accounts and sets them); skipped when unset, unless
//!   `RUSTDRIVE_REQUIRE_PYLOROS` is set. It deletes its folder at the end, which removes the
//!   folder's `parent` tuple; the two personal drives' tuples stay in the graph.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::io::Read as _;
use std::net::TcpListener;
use std::time::{Duration, Instant};

use rustdrive_client::Client;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_client::types::sharing::{CreatePermissionRequest, ShareRole, Subject, SubjectType};
use rustdrive_client::types::{ErrorCode, PageQuery};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, TestDatabase};

/// How soon another node must refuse a revoked grant (task 2.5).
const DEADLINE: Duration = Duration::from_secs(2);
/// `authz.pyloros.write_timeout_ms` of the live nodes; the quiet period after a cache clear is
/// this plus one second.
const WRITE_TIMEOUT_MS: u64 = 2000;

/// Any of these makes a missing database or object store a failure instead of a skip: CI sets
/// the first two, `tests/pyloros/rebac_contract.py` the last.
const REQUIRE: [&str; 3] = [
    "RUSTDRIVE_REQUIRE_DATABASE",
    "RUSTDRIVE_REQUIRE_CONFORMANCE",
    "RUSTDRIVE_REQUIRE_PYLOROS",
];

/// The shared database and object store, or `None` (and a note) when the test is skipped.
fn backing_services() -> Option<(String, String)> {
    let (Ok(db), Ok(s3)) = (
        std::env::var("RUSTDRIVE_TEST_DATABASE_URL"),
        std::env::var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        let required: Vec<&str> = REQUIRE
            .into_iter()
            .filter(|name| std::env::var_os(name).is_some())
            .collect();
        assert!(
            required.is_empty(),
            "{required:?} set but RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT is not"
        );
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return None;
    };
    Some((db, s3))
}

/// A Pyloros that accepts connections and never answers.
fn stalled_pyloros() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut stream in listener.incoming().flatten() {
            let mut buf = [0u8; 1024];
            let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
            let _ = stream.read(&mut buf);
            held.push(stream);
        }
    });
    url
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

#[tokio::test(flavor = "multi_thread")]
async fn an_unanswering_pyloros_is_503_never_a_denial_or_an_allow() {
    let Some((admin_url, s3)) = backing_services() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let token = |who: &str| issuer.member_token(who, "org-stalled", Duration::from_secs(600));
    // Pyloros names users by account UUID.
    let (alice, bob) = (Uuid::now_v7().to_string(), Uuid::now_v7().to_string());
    // The data comes first, through a node of the phase-1 backend on the same database.
    let seeding = cluster.start("api").await;
    let seed = |who: &str| Client::new(&seeding.url()).unwrap().with_token(token(who));
    let root = personal_root(&seed(&alice)).await;
    let shared = seed(&alice)
        .create_file(&folder("docs", root), None)
        .await
        .unwrap()
        .id;
    personal_root(&seed(&bob)).await;

    cluster.set("RUSTDRIVE_AUTHZ__BACKEND", "pyloros");
    cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__URL", &stalled_pyloros());
    cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID", "rustdrive-test");
    cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET", "not-a-secret");
    cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__REQUEST_TIMEOUT_MS", "300");
    cluster.set("RUSTDRIVE_AUTHZ__PYLOROS__WRITE_TIMEOUT_MS", "300");
    let node = cluster.start("api").await;
    let client = |who: &str| Client::new(&node.url()).unwrap().with_token(token(who));

    let started = Instant::now();
    let grant = CreatePermissionRequest {
        subject: Subject {
            kind: SubjectType::User,
            id: bob.clone(),
        },
        role: ShareRole::Viewer,
    };
    let errors = [
        client(&alice)
            .list_drives(&PageQuery::default())
            .await
            .unwrap_err(),
        client(&alice).get_file(shared).await.unwrap_err(),
        // Bob cannot read it, but only the graph may say so: no 404 either.
        client(&bob).get_file(shared).await.unwrap_err(),
        client(&alice)
            .create_permission(shared, &grant)
            .await
            .unwrap_err(),
    ];

    for err in &errors {
        assert_eq!(err.status(), Some(503), "{err:?}");
        assert_eq!(err.code(), Some(ErrorCode::Unavailable), "{err:?}");
    }
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "bounded by the request timeout"
    );
}

/// The live Pyloros the contract runner names, or `None` when it names none.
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

/// Reads `file` until `done` holds for the answer's status, at most `DEADLINE`; returns how
/// long it took.
async fn read_until(client: &Client, file: Uuid, done: impl Fn(Option<u16>) -> bool) -> Duration {
    let start = Instant::now();
    loop {
        let status = match client.get_file(file).await {
            Ok(_) => Some(200),
            Err(err) => err.status(),
        };
        if done(status) {
            return start.elapsed();
        }
        assert!(
            start.elapsed() < DEADLINE,
            "still {status:?} after {DEADLINE:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revocation_on_one_node_is_refused_by_another_within_two_seconds() {
    let Some(pyloros) = LivePyloros::from_env() else {
        return;
    };
    let Some((admin_url, s3)) = backing_services() else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster =
        Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    pyloros.configure(&mut cluster);
    let first = cluster.start("api").await;
    let second = cluster.start("api").await;
    let (alice, bob) = (&pyloros.users[0], &pyloros.users[1]);
    let token = |who: &str| issuer.member_token(who, &pyloros.org, Duration::from_secs(600));
    let alice_1 = Client::new(&first.url()).unwrap().with_token(token(alice));
    let bob_2 = Client::new(&second.url()).unwrap().with_token(token(bob));

    // Bob signs in once, so he is a user of the tenant Alice can share with.
    personal_root(&bob_2).await;
    let root = personal_root(&alice_1).await;
    let shared = alice_1
        .create_file(&folder("shared", root), None)
        .await
        .unwrap()
        .id;
    let err = bob_2.get_file(shared).await.unwrap_err();
    assert_eq!(err.status(), Some(404), "not shared yet: {err:?}");

    let grant = CreatePermissionRequest {
        subject: Subject {
            kind: SubjectType::User,
            id: bob.clone(),
        },
        role: ShareRole::Viewer,
    };
    let permission = alice_1.create_permission(shared, &grant).await.unwrap();
    read_until(&bob_2, shared, |s| s == Some(200)).await;
    // Past the quiet period the grant started, the second node caches Bob's access.
    tokio::time::sleep(Duration::from_millis(WRITE_TIMEOUT_MS) + Duration::from_secs(2)).await;
    bob_2.get_file(shared).await.unwrap();
    bob_2.get_file(shared).await.unwrap();

    alice_1
        .delete_permission(shared, permission.id)
        .await
        .unwrap();
    let took = read_until(&bob_2, shared, |s| s == Some(404)).await;
    eprintln!("the second node refused the revoked grant after {took:?}");
    let listed = bob_2
        .list_shared_with_me(&PageQuery::default())
        .await
        .unwrap();
    assert!(listed.items.iter().all(|i| i.file.id != shared));

    // Leave the shared dev graph as clean as the API allows: the folder's `parent` tuple goes.
    alice_1.delete_file(shared).await.unwrap();
}
