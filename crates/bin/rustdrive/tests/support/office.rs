//! An organization of two on served nodes, for the retention tests: a member with a personal
//! drive, and counsel, an admin who may also place legal holds.

use std::future::Future;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::types::files::{CreateFileRequest, CreateKind};
use rustdrive_client::types::legal_holds::{HoldOn, LegalHold, PlaceHoldRequest};
use rustdrive_client::types::versions::{ListVersionsQuery, Version};
use rustdrive_client::{Client, DownloadOptions, UploadTarget};
use uuid::Uuid;

use super::issuer::TestIssuer;
use super::node::{Cluster, Node, TestDatabase};

/// The database server and the object store, or `None` (skipped) without them; a failure when
/// CI requires them.
pub fn backing_services() -> Option<(String, String)> {
    let var = |name: &str| std::env::var(name).ok();
    if let (Some(db), Some(s3)) = (
        var("RUSTDRIVE_TEST_DATABASE_URL"),
        var("RUSTDRIVE_CONFORMANCE_ENDPOINT"),
    ) {
        return Some((db, s3));
    }
    for name in [
        "RUSTDRIVE_REQUIRE_DATABASE",
        "RUSTDRIVE_REQUIRE_CONFORMANCE",
    ] {
        assert!(
            var(name).is_none(),
            "{name} is set but the database or the object store is not"
        );
    }
    eprintln!("skipping: RUSTDRIVE_TEST_DATABASE_URL or RUSTDRIVE_CONFORMANCE_ENDPOINT unset");
    None
}

/// Retries `probe` until it answers `Some`.
pub async fn until<T, F>(what: &str, mut probe: impl FnMut() -> F) -> T
where
    F: Future<Output = Option<T>>,
{
    let start = Instant::now();
    loop {
        if let Some(found) = probe().await {
            return found;
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub struct Office {
    pub cluster: Cluster,
    pub org: String,
    /// The bearer tokens of the two.
    pub member: String,
    pub counsel: String,
    _issuer: Arc<TestIssuer>,
    _dir: tempfile::TempDir,
}

impl Office {
    /// On a database and a bucket of their own, with blob GC deleting after a day.
    pub async fn new(database: &str, s3: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let database = TestDatabase::new(database);
        let mut cluster = Cluster::new(database, s3, &issuer.url, dir.path()).await;
        for (key, value) in [
            ("RUSTDRIVE_DATABASE__MAX_CONNECTIONS", "30"),
            ("RUSTDRIVE_GC__MODE", "enforce"),
            ("RUSTDRIVE_GC__GRACE_HOURS", "24"),
            // Access keys ask the issuer for their owner's role.
            ("RUSTDRIVE_AUTHZ__PYLOROS__URL", &issuer.url),
            ("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_ID", "test"),
            ("RUSTDRIVE_AUTHZ__PYLOROS__CLIENT_SECRET", "test"),
            ("RUSTDRIVE_VIRUS_SCAN__BACKEND", "fake"),
            ("RUSTDRIVE_VIRUS_SCAN__ALLOW_FAKE", "true"),
        ] {
            cluster.set(key, value);
        }
        // Access keys need UUID subjects.
        let id = || Uuid::new_v4().to_string();
        let (org, lifetime) = (id(), Duration::from_hours(1));
        Self {
            member: issuer.member_token(&id(), &org, lifetime),
            counsel: issuer.counsel_token(&id(), &org, lifetime),
            cluster,
            org,
            _issuer: issuer,
            _dir: dir,
        }
    }

    pub fn member_on(&self, node: &Node) -> Client {
        Client::new(&node.url()).unwrap().with_token(&*self.member)
    }

    pub fn counsel_on(&self, node: &Node) -> Client {
        Client::new(&node.url()).unwrap().with_token(&*self.counsel)
    }
}

/// The caller's personal drive: its ID and its root folder.
pub async fn personal_drive(client: &Client) -> (Uuid, Uuid) {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives.drives.iter().find(|d| d.kind == DriveKind::Personal);
    let personal = personal.expect("a personal drive");
    (personal.id, personal.root_id)
}

pub async fn folder(client: &Client, parent: Uuid, name: &str) -> Uuid {
    let request = CreateFileRequest {
        name: name.into(),
        parent_id: parent,
        kind: CreateKind::Folder,
        shortcut_target_id: None,
        description: None,
    };
    client.create_file(&request, None).await.unwrap().id
}

pub async fn upload(client: &Client, parent_id: Uuid, name: &str, text: &str) -> Uuid {
    let name = name.to_owned();
    send(client, UploadTarget::NewFile { parent_id, name }, text).await
}

pub async fn new_version(client: &Client, file_id: Uuid, text: &str) {
    send(client, UploadTarget::NewVersion { file_id }, text).await;
}

async fn send(client: &Client, target: UploadTarget, text: &str) -> Uuid {
    let sent = client.upload_file(&target, "text/plain", text.to_owned());
    sent.await.unwrap().id
}

/// The versions of `file`, oldest first.
pub async fn versions(client: &Client, file: Uuid) -> Vec<Version> {
    let query = ListVersionsQuery::default();
    let mut versions = client.list_versions(file, &query).await.unwrap().versions;
    versions.reverse();
    versions
}

/// What each version of `file` says, oldest first.
pub async fn contents(client: &Client, file: Uuid) -> Vec<String> {
    let mut contents = Vec::new();
    for version in versions(client, file).await {
        let options = DownloadOptions {
            version_id: Some(version.id),
            ..DownloadOptions::default()
        };
        let body = client.download(file, &options).await.unwrap();
        let body = body.expect("a body").bytes().await.unwrap();
        contents.push(String::from_utf8(body.to_vec()).unwrap());
    }
    contents
}

pub async fn place_hold(counsel: &Client, name: &str, on: &[Uuid]) -> LegalHold {
    let request = PlaceHoldRequest {
        name: name.into(),
        reason: format!("the reason of {name}"),
        targets: on.iter().map(|node| HoldOn::NodeId(*node)).collect(),
    };
    counsel.place_legal_hold(&request).await.unwrap().hold
}
