//! The phase-1 exit test for resumable uploads (task 14.1), generalized for phase 7 (task 5.2,
//! decision S17). A large upload starts through one API endpoint with the Rust client's tus
//! support; the node serving it is killed while a chunk is streaming into it; the upload resumes
//! and finishes through another endpoint; the download must have the source's size and SHA-256.
//!
//! Two topologies:
//!
//! - **Two local nodes** (the default, what the nightly workflow runs): the test starts two API
//!   nodes sharing PostgreSQL and an S3 store, kills node 1 (SIGKILL) mid-chunk and finishes on
//!   node 2. It needs `RUSTDRIVE_TEST_DATABASE_URL` (PostgreSQL whose role may create
//!   databases, and `psql`) and `RUSTDRIVE_CONFORMANCE_ENDPOINT` (an S3 store with the dev
//!   credentials `rustdrive` / `rustdrive-dev-secret`, e.g. RustFS).
//! - **Endpoints served elsewhere** (a kind cluster, `loadtest/local/cluster.sh`): with
//!   `RUSTDRIVE_RESUMABLE_ENDPOINTS` set to a comma-separated list of base URLs (or one
//!   load-balanced URL), the upload starts through the first and finishes through the last.
//!   `RUSTDRIVE_RESUMABLE_TOKEN` is a member's access token for them, and
//!   `RUSTDRIVE_RESUMABLE_KILL_CMD` a command run with `sh -c` mid-chunk that kills or restarts
//!   the node serving the upload (`kubectl delete pod --force ...` in kind). It sees the upload
//!   in `RUSTDRIVE_RESUMABLE_UPLOAD_ID` and the acknowledged offset in
//!   `RUSTDRIVE_RESUMABLE_OFFSET`, and must exit 0. Only in this mode are requests failing at the
//!   transport, or with 502, 503 or 504 while the node restarts, retried (within
//!   [`RESUME_WAIT`], shared with the lease wait).
//!
//! `RUSTDRIVE_RESUMABLE_TEST_BYTES` (optional) is the upload size, 5 GiB by default; at least
//! two chunk multiples (10 MiB). A small size such as `67108864` takes one to two minutes,
//! mostly waiting for the killed node's 60 s chunk lease to lapse.
//!
//! Ignored by default: the nightly workflow runs it with `--ignored` at 5 GiB.
//!
//! ```text
//! cargo test --release -p rustdrive --test resumable_5gb -- --ignored --nocapture
//! ```
#![allow(clippy::unwrap_used, clippy::expect_used, reason = "test code")]

mod support;

use std::net::TcpListener;
use std::time::{Duration, Instant};

use rustdrive_client::types::ErrorCode;
use rustdrive_client::types::PageQuery;
use rustdrive_client::types::drives::DriveKind;
use rustdrive_client::{Client, DownloadOptions, Error, NewUpload, UploadTarget};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

const DEFAULT_BYTES: u64 = 5 << 30;
/// Chunks are at most this many chunk multiples (50 MiB at the server's 5 MiB).
const MAX_PARTS_PER_CHUNK: u64 = 10;
/// The killed node's chunk lease (60 s) has to lapse before another node may append, and a
/// restarted node has to come back.
const RESUME_WAIT: Duration = Duration::from_secs(180);
/// Upper bound for one request; a 50 MiB chunk over loopback takes well under a second.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
/// How long a node served elsewhere gets to start reading the interrupted chunk before the
/// kill command runs (its metrics are not reachable from here).
const READ_SETTLE: Duration = Duration::from_secs(1);

#[tokio::test(flavor = "multi_thread")]
#[ignore = "nightly: needs PostgreSQL and an S3 store, or served endpoints; run with --ignored"]
async fn resumable_upload_finishes_on_another_node_after_a_kill() {
    let size = upload_size();
    let mut nodes = match std::env::var("RUSTDRIVE_RESUMABLE_ENDPOINTS") {
        Ok(endpoints) => Nodes::served(&endpoints),
        Err(_) => Nodes::local().await,
    };

    let expected = sha256_of_content(size);
    let chunk = chunk_size(&nodes.first, size).await;
    let upload = create_upload(&nodes.first, size).await;
    eprintln!("uploading {size} bytes in chunks of {chunk}");

    // The first node stores the first half, then dies while the next chunk streams into it.
    let offset = append_until(&nodes.first, upload, size, size / 2, chunk).await;
    let interrupted = content(offset, chunk.min(size - offset));
    nodes.kill_mid_chunk(upload, offset, &interrupted).await;

    // The second tells where to continue: at what the first acknowledged, or at most one
    // chunk on.
    let mut retry = Retry::new(nodes.is_served());
    let resumed = current_offset(&nodes.second, upload, &mut retry).await;
    assert!(
        (offset..offset + chunk).contains(&resumed),
        "resumed at {resumed}, sent up to {offset}"
    );
    let file_id = finish(&nodes.second, upload, (size, resumed, chunk), &mut retry).await;
    // Evidence that the kill cut a chunk in flight: the node had stored part of it, or its
    // lease held the upload until it lapsed.
    eprintln!(
        "resumed at {resumed} after acknowledging {offset}; waited out {} conflict(s) and {} \
         restart error(s)",
        retry.conflicts, retry.restarts
    );

    let (length, digest) = download_digest(&nodes.second, file_id).await;
    assert_eq!(length, size, "downloaded size");
    assert!(digest == expected, "SHA-256 of the download differs");
    eprintln!("{size} bytes round-tripped across a killed node");
}

/// The endpoints the upload runs through, and how to kill the one serving it.
struct Nodes {
    first: Client,
    second: Client,
    token: String,
    /// Host and port of the first endpoint, for the raw `PATCH` that is cut off.
    first_addr: (String, u16),
    kill: Kill,
    /// What the local topology keeps alive for the test's duration. Declared after `kill`, so
    /// node 1 is gone before the cluster drops its database.
    _local: Option<LocalNodes>,
}

/// How the node serving the upload dies.
enum Kill {
    /// A local node this test started: SIGKILL, once it has read part of the chunk.
    Local(Node),
    /// A command run with `sh -c` (`RUSTDRIVE_RESUMABLE_KILL_CMD`).
    Command(String),
}

/// Fields drop in order: the second node goes before the cluster, which drops the database.
struct LocalNodes {
    _second: Node,
    _cluster: Cluster,
    _issuer: std::sync::Arc<TestIssuer>,
    _dir: tempfile::TempDir,
}

impl Nodes {
    /// Two API nodes on one fresh database, one S3 store and the test issuer.
    async fn local() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
        let token = issuer.member_token("resumable-user", "org-resumable", Duration::from_hours(6));
        let database = TestDatabase::new(&required("RUSTDRIVE_TEST_DATABASE_URL"));
        let s3 = required("RUSTDRIVE_CONFORMANCE_ENDPOINT");
        let cluster = Cluster::new(database, &s3, &issuer.url, dir.path()).await;
        let node1 = cluster.start("api").await;
        let node2 = cluster.start("api").await;
        Self {
            first: client(&node1.url(), &token),
            second: client(&node2.url(), &token),
            first_addr: ("127.0.0.1".to_owned(), node1.port),
            token,
            kill: Kill::Local(node1),
            _local: Some(LocalNodes {
                _second: node2,
                _cluster: cluster,
                _issuer: issuer,
                _dir: dir,
            }),
        }
    }

    /// Endpoints served elsewhere: `endpoints` is a comma-separated list of base URLs.
    fn served(endpoints: &str) -> Self {
        let urls: Vec<&str> = endpoints
            .split(',')
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .collect();
        let (Some(first), Some(last)) = (urls.first(), urls.last()) else {
            panic!("RUSTDRIVE_RESUMABLE_ENDPOINTS names no endpoint");
        };
        let token = required("RUSTDRIVE_RESUMABLE_TOKEN");
        Self {
            first: client(first, &token),
            second: client(last, &token),
            first_addr: host_and_port(first),
            token,
            kill: Kill::Command(required("RUSTDRIVE_RESUMABLE_KILL_CMD")),
            _local: None,
        }
    }

    /// Whether the endpoints are served elsewhere (killed by a command).
    fn is_served(&self) -> bool {
        matches!(self.kill, Kill::Command(_))
    }

    /// Sends a `PATCH` head and half the chunk to the first endpoint, waits until the node is
    /// reading the body, and kills it. Raw TCP, so the request is cut at a known point.
    async fn kill_mid_chunk(&mut self, upload: Uuid, offset: u64, chunk: &[u8]) {
        let before = self.kill.read_mark().await;
        let (host, port) = &self.first_addr;
        let mut stream = tokio::net::TcpStream::connect((host.as_str(), *port))
            .await
            .unwrap();
        let head = format!(
            "PATCH /v1/uploads/{upload} HTTP/1.1\r\nHost: {host}:{port}\r\n\
             Authorization: Bearer {token}\r\nTus-Resumable: 1.0.0\r\nUpload-Offset: {offset}\r\n\
             Content-Type: application/offset+octet-stream\r\nContent-Length: {len}\r\n\r\n",
            token = self.token,
            len = chunk.len(),
        );
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&chunk[..chunk.len() / 2]).await.unwrap();
        stream.flush().await.unwrap();
        self.kill.wait_until_read(before).await;
        self.kill.run(upload, offset);
        drop(stream);
    }
}

impl Kill {
    /// What the node has read so far, to tell when it reads the interrupted chunk.
    async fn read_mark(&self) -> u64 {
        match self {
            Self::Local(node) => node.upload_bytes().await,
            Self::Command(_) => 0,
        }
    }

    async fn wait_until_read(&self, before: u64) {
        let Self::Local(node) = self else {
            tokio::time::sleep(READ_SETTLE).await;
            return;
        };
        let start = Instant::now();
        while node.upload_bytes().await <= before {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "node 1 never read the chunk"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn run(&mut self, upload: Uuid, offset: u64) {
        match self {
            Self::Local(node) => node.kill(),
            Self::Command(command) => {
                eprintln!("running the kill command: {command}");
                let status = std::process::Command::new("sh")
                    .args(["-c", command.as_str()])
                    .env("RUSTDRIVE_RESUMABLE_UPLOAD_ID", upload.to_string())
                    .env("RUSTDRIVE_RESUMABLE_OFFSET", offset.to_string())
                    .status()
                    .expect("run the kill command");
                assert!(status.success(), "the kill command failed: {status}");
            }
        }
    }
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for this test"))
}

fn upload_size() -> u64 {
    std::env::var("RUSTDRIVE_RESUMABLE_TEST_BYTES")
        .map_or(DEFAULT_BYTES, |v| v.parse().expect("a byte count"))
}

fn client(url: &str, token: &str) -> Client {
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .unwrap();
    Client::with_http(http, url).unwrap().with_token(token)
}

/// The host and port a plain-HTTP base URL names.
fn host_and_port(url: &str) -> (String, u16) {
    let parsed = reqwest::Url::parse(url).expect("an endpoint URL");
    assert_eq!(
        parsed.scheme(),
        "http",
        "the interrupted chunk is sent over plain TCP: {url}"
    );
    let host = parsed.host_str().expect("a host").to_owned();
    (host, parsed.port_or_known_default().expect("a port"))
}

/// A multiple of the server's chunk multiple, small enough for four chunks or more.
async fn chunk_size(client: &Client, size: u64) -> u64 {
    let multiple = client
        .upload_options()
        .await
        .unwrap()
        .chunk_multiple
        .expect("Rustdrive-Chunk-Multiple");
    assert!(
        size >= 2 * multiple,
        "the size must span two chunks of {multiple} bytes"
    );
    multiple * (size / (4 * multiple)).clamp(1, MAX_PARTS_PER_CHUNK)
}

/// Starts the upload in the root of the caller's personal drive (its first request also
/// provisions the tenant). The name is unique, so runs against long-lived endpoints do not
/// collide.
async fn create_upload(client: &Client, size: u64) -> Uuid {
    let drives = client.list_drives(&PageQuery::default()).await.unwrap();
    let personal = drives
        .drives
        .iter()
        .find(|d| d.kind == DriveKind::Personal)
        .expect("a personal drive");
    let upload = NewUpload {
        target: UploadTarget::NewFile {
            parent_id: personal.root_id,
            name: format!("large-{}.bin", Uuid::new_v4()),
        },
        length: size,
        mime_type: Some("application/octet-stream".into()),
    };
    client.create_upload(&upload).await.unwrap()
}

/// Appends chunks of an upload of `size` bytes until at least `until` bytes are stored;
/// returns the offset.
async fn append_until(client: &Client, upload: Uuid, size: u64, until: u64, chunk: u64) -> u64 {
    let mut offset = 0;
    while offset < until {
        let bytes = content(offset, chunk.min(size - offset));
        offset = client
            .append_chunk(upload, offset, bytes)
            .await
            .unwrap()
            .offset;
    }
    offset
}

/// Which failed requests the test waits out, all within one [`RESUME_WAIT`]: always the
/// killed node's lease (`conflict`); for endpoints served elsewhere also a restarting node (no
/// connection, or a proxy's 502, 503 or 504). Counts what it waited out.
struct Retry {
    served: bool,
    deadline: Instant,
    conflicts: u32,
    restarts: u32,
}

impl Retry {
    fn new(served: bool) -> Self {
        Self {
            served,
            deadline: Instant::now() + RESUME_WAIT,
            conflicts: 0,
            restarts: 0,
        }
    }

    /// Whether `error` may be retried; if so, counts it and pauses before the retry.
    async fn wait_out(&mut self, error: &Error) -> bool {
        if Instant::now() >= self.deadline {
            return false;
        }
        if error.code() == Some(ErrorCode::Conflict) {
            self.conflicts += 1;
        } else if self.served && restarting(error) {
            self.restarts += 1;
        } else {
            return false;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        true
    }
}

fn restarting(error: &Error) -> bool {
    matches!(error, Error::Transport(_)) || matches!(error.status(), Some(502..=504))
}

/// The upload's offset as `client` reports it, waiting out what `retry` allows.
async fn current_offset(client: &Client, upload: Uuid, retry: &mut Retry) -> u64 {
    loop {
        match client.upload_offset(upload).await {
            Ok(status) => return status.offset,
            Err(e) if retry.wait_out(&e).await => {}
            Err(e) => panic!("reading the upload offset failed: {e}"),
        }
    }
}

/// Appends the rest of an upload of `size` bytes from `offset` in chunks of `chunk`, waiting
/// out what `retry` allows, and returns the file the upload created.
async fn finish(
    client: &Client,
    upload: Uuid,
    (size, offset, chunk): (u64, u64, u64),
    retry: &mut Retry,
) -> Uuid {
    let mut offset = offset;
    loop {
        let bytes = content(offset, chunk.min(size - offset));
        match client.append_chunk(upload, offset, bytes).await {
            Ok(ack) if ack.offset == size => return ack.file_id.expect("Rustdrive-File-Id"),
            Ok(ack) => offset = ack.offset,
            Err(e) if retry.wait_out(&e).await => {
                // A request cut off by a restart may have stored part of its chunk.
                if retry.served {
                    offset = current_offset(client, upload, retry).await;
                }
            }
            Err(e) => panic!("append at {offset} failed: {e}"),
        }
    }
}

async fn download_digest(client: &Client, file_id: Uuid) -> (u64, Vec<u8>) {
    let mut body = client
        .download(file_id, &DownloadOptions::default())
        .await
        .unwrap()
        .expect("content");
    let mut hasher = Sha256::new();
    let mut length = 0;
    while let Some(bytes) = body.chunk().await.unwrap() {
        length += bytes.len() as u64;
        hasher.update(&bytes);
    }
    (length, hasher.finalize().to_vec())
}

/// Deterministic pseudo-random content: every 8-byte word is a function of its position, so
/// any range can be produced again without keeping the file.
fn content(offset: u64, len: u64) -> Vec<u8> {
    assert!(offset.is_multiple_of(8), "chunks start at multiples of 8");
    let len = usize::try_from(len).unwrap();
    let mut bytes = vec![0; len.next_multiple_of(8)];
    let (words, _) = bytes.as_chunks_mut::<8>();
    for (i, word) in words.iter_mut().enumerate() {
        *word = splitmix64(offset / 8 + i as u64).to_le_bytes();
    }
    bytes.truncate(len);
    bytes
}

fn sha256_of_content(size: u64) -> Vec<u8> {
    const BLOCK: u64 = 8 << 20;
    let mut hasher = Sha256::new();
    let mut offset = 0;
    while offset < size {
        let len = BLOCK.min(size - offset);
        hasher.update(content(offset, len));
        offset += len;
    }
    hasher.finalize().to_vec()
}

fn splitmix64(index: u64) -> u64 {
    let mut z = index.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
