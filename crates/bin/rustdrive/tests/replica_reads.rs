//! Read replicas through a real `rustdrive serve --role api` (phase 7, task 1.5, decision S7),
//! driven by the client crate, which echoes `X-Rustdrive-Consistency`.
//!
//! - Without `database.replica_url` nothing changes: no token is sent, every read works, and
//!   `rustdrive_replica_reads_total` stays empty. Needs `RUSTDRIVE_TEST_DATABASE_URL` (and
//!   `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev credentials).
//! - With the pair of `deploy/compose.replica.yaml` (`RUSTDRIVE_TEST_REPLICA_PRIMARY_URL`,
//!   `RUSTDRIVE_TEST_REPLICA_URL`; the replica applies WAL two seconds late) the node reads its
//!   listings from the replica: the client that created a folder lists it at once (through the
//!   primary within the 200 ms wait, then through the caught-up replica), while a client without
//!   a token reads the lagging replica. A client that saw the folder in the change feed got a
//!   token with it and lists the folder at once too, and an idempotent create carries a token.
//!   Tokens name the tenant's placement (phase 8, T10): the phase-7 form of an epoch-1 token
//!   keeps the replica read, and the same position from another placement reads the primary.
//!
//! Each case skips when its variables are unset.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::time::{Duration, Instant};

use rustdrive_client::Client;

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::changes::ListChangesQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind, ListFilesQuery};
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

const REPLICA_READS: &str = "rustdrive_replica_reads_total";

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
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

async fn create_folder(client: &Client, parent: Uuid, name: &str) {
    let request = CreateFileRequest {
        name: name.into(),
        parent_id: parent,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    client.create_file(&request, None).await.unwrap();
}

async fn names(client: &Client, parent: Uuid) -> Vec<String> {
    let query = ListFilesQuery {
        parent_id: Some(parent),
        ..ListFilesQuery::default()
    };
    let list = client.list_files(&query).await.unwrap();
    list.files.into_iter().map(|f| f.name).collect()
}

async fn reads(node: &Node, target: &str) -> u64 {
    node.metric(&format!(
        "{REPLICA_READS}{{target=\"{target}\",shard=\"s0\"}}"
    ))
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_replica_nothing_changes() {
    let (Some(admin_url), Some(s3)) = (
        env("RUSTDRIVE_TEST_DATABASE_URL"),
        env("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let cluster = Cluster::new(TestDatabase::new(&admin_url), &s3, &issuer.url, dir.path()).await;
    let node = cluster.start("api").await;
    let token = issuer.member_token("alice", "org-no-replica", Duration::from_secs(600));
    let client = Client::new(&node.url()).unwrap().with_token(token);
    let root = personal_root(&client).await;
    create_folder(&client, root, "fresh").await;
    assert_eq!(names(&client, root).await, ["fresh"]);
    assert_eq!(client.consistency_token(), None);
    assert_eq!(node.metric(REPLICA_READS).await, 0);
}

/// A database of the pair, reachable on the replica once its creation has been replayed.
async fn replica_of(replica_url: &str, database_url: &str) -> String {
    let (_, name) = database_url.rsplit_once('/').unwrap();
    let (base, _) = replica_url.rsplit_once('/').unwrap();
    let url = format!("{base}/{name}");
    let started = Instant::now();
    loop {
        let ready = std::process::Command::new("psql")
            .args([url.as_str(), "-qtAc", "SELECT 1"])
            .output()
            .is_ok_and(|out| out.status.success());
        if ready {
            return url;
        }
        assert!(started.elapsed() < Duration::from_secs(30), "no replica");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_reads_its_own_writes_through_a_lagging_replica() {
    let (Some(primary), Some(replica), Some(s3)) = (
        env("RUSTDRIVE_TEST_REPLICA_PRIMARY_URL"),
        env("RUSTDRIVE_TEST_REPLICA_URL"),
        env("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) else {
        eprintln!(
            "skipping: RUSTDRIVE_TEST_REPLICA_PRIMARY_URL, RUSTDRIVE_TEST_REPLICA_URL or \
             RUSTDRIVE_CONFORMANCE_ENDPOINT unset"
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let mut cluster = Cluster::new(TestDatabase::new(&primary), &s3, &issuer.url, dir.path()).await;
    let replica_url = replica_of(&replica, cluster.database_url()).await;
    cluster.set("RUSTDRIVE_DATABASE__REPLICA_URL", &replica_url);
    cluster.set("RUSTDRIVE_DATABASE__REPLICA_MAX_WAIT_MS", "200");
    let node = cluster.start("api").await;
    let token = || issuer.member_token("alice", "org-replica", Duration::from_secs(600));
    let writer = Client::new(&node.url()).unwrap().with_token(token());

    // Signing in provisions the tenant: a write, so the answer carries a token.
    let root = personal_root(&writer).await;
    assert!(writer.consistency_token().is_some());
    // Let the replica replay the provisioning, so only the next write is missing there.
    tokio::time::sleep(Duration::from_secs(3)).await;
    // A third tab follows the change feed from here.
    let feed_tab = Client::new(&node.url()).unwrap().with_token(token());
    let cursor = feed_tab.start_cursor().await.unwrap().cursor;

    create_folder(&writer, root, "fresh").await;
    let started = Instant::now();
    // With the token, the 200 ms wait runs out: the primary lists the new folder.
    let before = counts(&node).await;
    assert_eq!(names(&writer, root).await, ["fresh"]);
    let after = counts(&node).await;
    assert!(after.primary > before.primary && after.replica == before.replica);

    // Another tab of the same user, with no token yet: the replica, two seconds behind.
    let other_tab = Client::new(&node.url()).unwrap().with_token(token());
    assert_eq!(names(&other_tab, root).await.len(), 0, "no lag seen");
    assert!(started.elapsed() < Duration::from_millis(1500), "too slow");
    let before = after;
    let after = counts(&node).await;
    assert!(after.replica > before.replica && after.primary == before.primary);

    // The feed tab sees the new folder in the change feed, whose page carries a token (it wrote
    // nothing), so the listing it reloads for the change reads the primary and shows it.
    let query = ListChangesQuery {
        cursor,
        drive_id: None,
        page_size: None,
    };
    let changes = feed_tab.list_changes(&query).await.unwrap().changes;
    assert!(
        changes.iter().any(|c| c.kind == "file.created"),
        "{changes:?}"
    );
    assert!(feed_tab.consistency_token().is_some());
    let before = after;
    assert_eq!(names(&feed_tab, root).await, ["fresh"]);
    let after = counts(&node).await;
    assert!(
        after.primary > before.primary,
        "the replica had caught up already"
    );

    // Once the replica has replayed the write, both read it there.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let before = after;
    assert_eq!(names(&writer, root).await, ["fresh"]);
    assert_eq!(names(&other_tab, root).await, ["fresh"]);
    let after = counts(&node).await;
    assert!(after.replica > before.replica && after.primary == before.primary);

    // Phase 8 (T10): the token names the tenant's placement, epoch 1 for a tenant that never
    // moved. Its phase-7 form keeps the replica read; the same position under another placement's
    // epoch (here a later one the tenant never had: the moved-tenant case is W2-MOVE-CORE's
    // tenant_move.rs) is for another shard's database, so the replica is not asked and the read
    // counts as the primary's.
    let sent = writer.consistency_token().unwrap();
    let position = sent.strip_prefix("e1:").expect("an epoch-1 token");
    let raw = |consistency: String| list_raw(&node, token(), root, consistency);
    let before = after;
    raw(position.to_owned()).await;
    let after = counts(&node).await;
    assert!(after.replica > before.replica && after.primary == before.primary);
    let before = after;
    raw(format!("e2:{position}")).await;
    let after = counts(&node).await;
    assert!(after.primary > before.primary && after.replica == before.replica);

    // An idempotent create runs its handler on a task of its own; its answer still carries a
    // token, past its commit.
    let keyed = Client::new(&node.url()).unwrap().with_token(token());
    let request = CreateFileRequest {
        name: "keyed".into(),
        parent_id: root,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    keyed
        .create_file(&request, Some("replica-key-1"))
        .await
        .unwrap();
    assert!(keyed.consistency_token().is_some());
    assert!(names(&keyed, root).await.contains(&"keyed".to_owned()));
}

/// Lists `parent` sending `consistency` as it is: the client only echoes tokens it received.
async fn list_raw(node: &Node, bearer: String, parent: Uuid, consistency: String) {
    let response = reqwest::Client::new()
        .get(format!("{}/v1/files", node.url()))
        .query(&[("parentId", parent.to_string())])
        .bearer_auth(bearer)
        .header("x-rustdrive-consistency", consistency)
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert!(status.is_success(), "{status}: {body}");
}

/// `rustdrive_replica_reads_total` by target.
struct Counts {
    primary: u64,
    replica: u64,
}

async fn counts(node: &Node) -> Counts {
    Counts {
        primary: reads(node, "primary").await,
        replica: reads(node, "replica").await,
    }
}
