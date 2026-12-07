//! The Kubo and Cluster adapters against real nodes (task 2.1): adds without a pin, pin,
//! status, unpin, ranged reads, wrapped directories, key import and IPNS publish resolving to
//! the CID.
//!
//! Needs `RUSTDRIVE_KUBO_URL` (the Kubo RPC) and, for the cluster tests,
//! `RUSTDRIVE_CLUSTER_URL` (the IPFS Cluster REST API in front of that Kubo); each test is
//! skipped while its variable is unset and fails when it is set but the node does not answer
//! (decision C21). Content is random per run; pins and keys are removed at the end.
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures::{StreamExt, TryStreamExt, stream};
use rustdrive_application::ErrorCode;
use rustdrive_application::fakes::{FakeBlobStore, FakeIpfs};
use rustdrive_application::ports::blob_store::{BlobStore, ByteRange, ByteStream};
use rustdrive_application::ports::kms::KeyMaterial;
use rustdrive_application::ports::{AddOptions, DirectoryEntry, IpfsPinStatus, IpfsPort};
use rustdrive_application::publishing::CiphertextStream;
use rustdrive_domain::{Cid, IpfsMode, SitePath};
use rustdrive_ipfs_kubo::{ClusterIpfs, ClusterSettings, KuboIpfs, KuboSettings};
use sha2::{Digest, Sha256};

/// The empty UnixFS directory, CIDv1.
const EMPTY_DIRECTORY: &str = "bafybeiczsscdsbs7ffqz55asqdf3smv6klcw3gofszvwlyarci47bgf354";

fn kubo_url() -> Option<String> {
    std::env::var("RUSTDRIVE_KUBO_URL").ok()
}

fn cluster_url() -> Option<String> {
    std::env::var("RUSTDRIVE_CLUSTER_URL").ok()
}

fn kubo_settings(url: &str) -> KuboSettings {
    KuboSettings {
        rpc_url: url.to_owned(),
        timeout: Duration::from_secs(60),
    }
}

fn kubo(url: &str) -> KuboIpfs {
    KuboIpfs::new(&kubo_settings(url)).unwrap()
}

fn cluster(cluster: &str, kubo: &str) -> ClusterIpfs {
    ClusterIpfs::new(&ClusterSettings {
        cluster_url: cluster.to_owned(),
        token: None,
        kubo: kubo_settings(kubo),
    })
    .unwrap()
}

/// `len` bytes no other run produced.
fn random_bytes(len: usize) -> Vec<u8> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nonce = format!(
        "{:?}-{}-{}",
        std::time::SystemTime::now(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let mut out = Vec::with_capacity(len + 32);
    let mut block = Sha256::digest(nonce.as_bytes()).to_vec();
    while out.len() < len {
        block = Sha256::digest(&block).to_vec();
        out.extend_from_slice(&block);
    }
    out.truncate(len);
    out
}

async fn ciphertext(bytes: &[u8]) -> CiphertextStream {
    let blobs = Arc::new(FakeBlobStore::default());
    let body: ByteStream = stream::iter([Ok(Bytes::copy_from_slice(bytes))]).boxed();
    blobs.put("t/obj", body, bytes.len() as u64).await.unwrap();
    CiphertextStream::open(&*blobs, "t/obj", bytes.len() as u64)
        .await
        .unwrap()
}

async fn collect(stream: ByteStream) -> Vec<u8> {
    let chunks: Vec<Bytes> = stream.try_collect().await.unwrap();
    chunks.concat()
}

fn entry(path: &str, bytes: &[u8]) -> DirectoryEntry {
    DirectoryEntry {
        path: SitePath::from_segments(path.split('/')).unwrap(),
        size: bytes.len() as u64,
        content: stream::iter([Ok(Bytes::copy_from_slice(bytes))]).boxed(),
    }
}

/// A raw RPC call the adapter does not make, for checks (`name/resolve`, `cat` of a path).
async fn rpc(url: &str, command: &str, arg: &str) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("{url}/api/v0/{command}"))
        .query(&[("arg", arg)])
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn ipfs_kubo_adds_without_pinning_then_pins_and_unpins() {
    let Some(url) = kubo_url() else { return };
    let node = kubo(&url);
    let info = node.readiness().await.unwrap();
    assert_eq!(info.mode, IpfsMode::Sidecar);
    assert!(!info.peer_id.is_empty() && !info.version.is_empty());

    let bytes = random_bytes(1024);
    let cid = node
        .add(ciphertext(&bytes).await, AddOptions::default())
        .await
        .unwrap();
    // One chunk: Kubo's CIDv1 raw leaf, which the fake reproduces.
    assert_eq!(cid, FakeIpfs::cid_of(&bytes));
    assert_eq!(
        node.pin_status(&cid).await.unwrap(),
        IpfsPinStatus::NotPinned
    );

    node.pin(&cid).await.unwrap();
    node.pin(&cid).await.unwrap();
    assert_eq!(node.pin_status(&cid).await.unwrap(), IpfsPinStatus::Pinned);

    node.unpin(&cid).await.unwrap();
    node.unpin(&cid).await.unwrap();
    assert_eq!(
        node.pin_status(&cid).await.unwrap(),
        IpfsPinStatus::NotPinned
    );
}

#[tokio::test]
async fn ipfs_kubo_reads_ranges_across_chunks() {
    let Some(url) = kubo_url() else { return };
    let node = kubo(&url);
    // Two chunks and a bit: a dag-pb root over raw leaves.
    let bytes = random_bytes(600 * 1024);
    let cid = node
        .add(ciphertext(&bytes).await, AddOptions::default())
        .await
        .unwrap();
    assert!(cid.as_str().starts_with("bafybei"), "{cid}");

    let across = ByteRange::new(262_000, 263_000).unwrap();
    let read = collect(node.cat_range(&cid, across).await.unwrap()).await;
    assert_eq!(read, &bytes[262_000..=263_000]);

    let past_end = ByteRange::new(614_000, 700_000).unwrap();
    let read = collect(node.cat_range(&cid, past_end).await.unwrap()).await;
    assert_eq!(read, &bytes[614_000..]);

    let beyond = ByteRange::new(700_000, 700_010).unwrap();
    let err = node.cat_range(&cid, beyond).await.err().unwrap();
    assert_eq!(err.code(), ErrorCode::RangeNotSatisfiable);

    // A CID the node does not hold is not searched for on the network.
    let absent = FakeIpfs::cid_of(&random_bytes(64));
    let err = node
        .cat_range(&absent, ByteRange::new(0, 1).unwrap())
        .await
        .err()
        .unwrap();
    assert_eq!(err.code(), ErrorCode::NotFound);
    assert_eq!(
        node.pin_status(&absent).await.unwrap(),
        IpfsPinStatus::NotPinned
    );
    // Pinning content the node lost is not retried: the caller adds it again.
    let err = node.pin(&absent).await.unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn ipfs_kubo_adds_a_wrapped_directory_and_the_empty_one() {
    let Some(url) = kubo_url() else { return };
    let node = kubo(&url);
    let index = random_bytes(100);
    let style = random_bytes(300 * 1024);
    let odd = random_bytes(10);
    let root = node
        .add_directory(vec![
            entry("index.html", &index),
            entry("docs/a b+c.html", &odd),
            entry("css/site.css", &style),
        ])
        .await
        .unwrap();
    for (path, expected) in [
        ("index.html", &index),
        ("css/site.css", &style),
        ("docs/a b+c.html", &odd),
    ] {
        let response = rpc(&url, "cat", &format!("/ipfs/{root}/{path}")).await;
        assert!(response.status().is_success(), "{path}");
        assert_eq!(
            &response.bytes().await.unwrap()[..],
            &expected[..],
            "{path}"
        );
    }
    let empty = node.add_directory(Vec::new()).await.unwrap();
    assert_eq!(empty.as_str(), EMPTY_DIRECTORY);
    node.pin(&empty).await.unwrap();
    assert_eq!(
        node.pin_status(&empty).await.unwrap(),
        IpfsPinStatus::Pinned
    );
}

#[tokio::test]
async fn ipfs_kubo_imports_a_key_and_publishes_a_name_resolving_to_the_cid() {
    let Some(url) = kubo_url() else { return };
    let node = kubo(&url);
    let bytes = random_bytes(512);
    let cid = node
        .add(ciphertext(&bytes).await, AddOptions::default())
        .await
        .unwrap();
    let seed = random_bytes(32);
    let name = format!("rd-test-{}", hex_of(&random_bytes(6)));

    let ipns = node
        .import_key(&name, &KeyMaterial::new(seed.clone()))
        .await
        .unwrap();
    // The same key again is accepted; another key under the name is not.
    let again = node
        .import_key(&name, &KeyMaterial::new(seed.clone()))
        .await
        .unwrap();
    assert_eq!(again, ipns);
    let other = node
        .import_key(&name, &KeyMaterial::new(random_bytes(32)))
        .await
        .unwrap_err();
    assert_eq!(other.code(), ErrorCode::Conflict);
    let listed = node.list_keys().await.unwrap();
    assert!(listed.iter().any(|k| k.name == name && k.ipns == ipns));

    let published = node
        .name_publish(&name, &cid, Duration::from_hours(48))
        .await
        .unwrap();
    assert_eq!(published, ipns);
    let resolved: serde_json::Value = rpc(&url, "name/resolve", ipns.as_str())
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(resolved["Path"], format!("/ipfs/{cid}"));

    node.remove_key(&name).await.unwrap();
    node.remove_key(&name).await.unwrap();
    let listed = node.list_keys().await.unwrap();
    assert!(!listed.iter().any(|k| k.name == name));
}

#[tokio::test]
async fn ipfs_kubo_cluster_adds_without_pinning_then_pins_and_unpins() {
    let (Some(cluster_url), Some(kubo_url)) = (cluster_url(), kubo_url()) else {
        return;
    };
    let node = cluster(&cluster_url, &kubo_url);
    let info = node.readiness().await.unwrap();
    assert_eq!(info.mode, IpfsMode::Cluster);

    let bytes = random_bytes(2048);
    let cid = node
        .add(ciphertext(&bytes).await, AddOptions::default())
        .await
        .unwrap();
    assert_eq!(cid, FakeIpfs::cid_of(&bytes));
    assert_eq!(
        node.pin_status(&cid).await.unwrap(),
        IpfsPinStatus::NotPinned
    );

    node.pin(&cid).await.unwrap();
    wait_for(&node, &cid, IpfsPinStatus::Pinned).await;
    // Reads and the Kubo pin go through the Kubo peer.
    let read = collect(
        node.cat_range(&cid, ByteRange::new(10, 19).unwrap())
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(read, &bytes[10..20]);
    assert_eq!(
        kubo(&kubo_url).pin_status(&cid).await.unwrap(),
        IpfsPinStatus::Pinned
    );

    node.unpin(&cid).await.unwrap();
    node.unpin(&cid).await.unwrap();
    wait_for(&node, &cid, IpfsPinStatus::NotPinned).await;
}

#[tokio::test]
async fn ipfs_kubo_cluster_adds_a_directory() {
    let (Some(cluster_url), Some(kubo_url)) = (cluster_url(), kubo_url()) else {
        return;
    };
    let node = cluster(&cluster_url, &kubo_url);
    let index = random_bytes(64);
    let root = node
        .add_directory(vec![entry("index.html", &index), entry("a/b.txt", b"b")])
        .await
        .unwrap();
    let local = kubo(&kubo_url)
        .add_directory(vec![entry("a/b.txt", b"b"), entry("index.html", &index)])
        .await
        .unwrap();
    assert_eq!(root, local, "the cluster and Kubo build the same directory");
    assert_eq!(
        node.add_directory(Vec::new()).await.unwrap().as_str(),
        EMPTY_DIRECTORY
    );
}

/// Polls the cluster's view of `cid` until it reaches `want` (pins replicate asynchronously).
async fn wait_for(node: &ClusterIpfs, cid: &Cid, want: IpfsPinStatus) {
    for _ in 0..100 {
        if node.pin_status(cid).await.unwrap() == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{cid} never reached {want:?}");
}

fn hex_of(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[tokio::test]
async fn an_unreachable_node_is_unavailable() {
    let node = kubo("http://127.0.0.1:1");
    assert_eq!(
        node.readiness().await.unwrap_err().code(),
        ErrorCode::Unavailable
    );
    let cluster = cluster("http://127.0.0.1:1", "http://127.0.0.1:1");
    let cid = FakeIpfs::cid_of(b"x");
    assert_eq!(
        cluster.pin(&cid).await.unwrap_err().code(),
        ErrorCode::Unavailable
    );
}
