//! The phase-1 exit test for resumable uploads (task 14.1). Two API nodes share PostgreSQL and
//! an S3 store. A large upload starts through node 1 with the Rust client's tus support; node 1
//! is killed (SIGKILL) while a chunk is streaming into it; the upload resumes and finishes
//! through node 2; the download from node 2 must have the source's size and SHA-256.
//!
//! Ignored by default: the nightly workflow runs it with `--ignored` at 5 GiB. It needs
//! - `RUSTDRIVE_TEST_DATABASE_URL`: PostgreSQL whose role may create databases, and `psql`;
//! - `RUSTDRIVE_CONFORMANCE_ENDPOINT`: an S3 store with the dev credentials (`rustdrive` /
//!   `rustdrive-dev-secret`), e.g. RustFS;
//! - `RUSTDRIVE_RESUMABLE_TEST_BYTES` (optional): the upload size, 5 GiB by default. At least
//!   two chunk multiples (10 MiB). A small size such as `31457280` takes about a minute and a
//!   half, mostly waiting for the killed node's 60 s chunk lease to lapse.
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
use rustdrive_client::{Client, DownloadOptions, NewUpload, UploadTarget};
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;
use uuid::Uuid;

use support::issuer::TestIssuer;
use support::node::{Cluster, Node, TestDatabase};

const DEFAULT_BYTES: u64 = 5 << 30;
/// Chunks are at most this many chunk multiples (50 MiB at the server's 5 MiB).
const MAX_PARTS_PER_CHUNK: u64 = 10;
/// The killed node's chunk lease (60 s) has to lapse before another node may append.
const LEASE_WAIT: Duration = Duration::from_secs(180);
/// Upper bound for one request; a 50 MiB chunk over loopback takes well under a second.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

#[tokio::test(flavor = "multi_thread")]
#[ignore = "nightly: needs PostgreSQL and an S3 store; run with --ignored"]
async fn resumable_upload_finishes_on_another_node_after_a_kill() {
    let size = upload_size();
    let dir = tempfile::tempdir().unwrap();
    let issuer = TestIssuer::start(TcpListener::bind("127.0.0.1:0").unwrap());
    let token = issuer.member_token("resumable-user", "org-resumable", Duration::from_hours(6));
    let database = TestDatabase::new(&required("RUSTDRIVE_TEST_DATABASE_URL"));
    let s3 = required("RUSTDRIVE_CONFORMANCE_ENDPOINT");
    let cluster = Cluster::new(database, &s3, &issuer.url, dir.path()).await;
    let mut node1 = cluster.start("api").await;
    let node2 = cluster.start("api").await;
    let (client1, client2) = (client(&node1, &token), client(&node2, &token));

    let expected = sha256_of_content(size);
    let chunk = chunk_size(&client1, size).await;
    let upload = create_upload(&client1, size).await;
    eprintln!("uploading {size} bytes in chunks of {chunk}");

    // Node 1 stores the first half, then dies while the next chunk streams into it.
    let offset = append_until(&client1, upload, size, size / 2, chunk).await;
    let interrupted = content(offset, chunk.min(size - offset));
    kill_mid_chunk(&mut node1, &token, upload, offset, &interrupted).await;

    // Node 2 tells where to continue: at what node 1 acknowledged, or at most one chunk on.
    let resumed = client2.upload_offset(upload).await.unwrap().offset;
    assert!(
        (offset..offset + chunk).contains(&resumed),
        "resumed at {resumed}, sent up to {offset}"
    );
    let file_id = finish(&client2, upload, size, resumed, chunk).await;

    let (length, digest) = download_digest(&client2, file_id).await;
    assert_eq!(length, size, "downloaded size");
    assert!(digest == expected, "SHA-256 of the download differs");
    eprintln!("{size} bytes round-tripped across a killed node");
}

fn required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set for this test"))
}

fn upload_size() -> u64 {
    std::env::var("RUSTDRIVE_RESUMABLE_TEST_BYTES")
        .map_or(DEFAULT_BYTES, |v| v.parse().expect("a byte count"))
}

fn client(node: &Node, token: &str) -> Client {
    let http = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .build()
        .unwrap();
    Client::with_http(http, &node.url())
        .unwrap()
        .with_token(token)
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
/// provisions the tenant).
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
            name: "large.bin".into(),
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

/// Sends a `PATCH` head and half the chunk to `node`, waits until the node is reading the
/// body, and kills it. Raw TCP, so the request is cut at a known point.
async fn kill_mid_chunk(node: &mut Node, token: &str, upload: Uuid, offset: u64, chunk: &[u8]) {
    let before = node.upload_bytes().await;
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", node.port))
        .await
        .unwrap();
    let head = format!(
        "PATCH /v1/uploads/{upload} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Authorization: Bearer {token}\r\nTus-Resumable: 1.0.0\r\nUpload-Offset: {offset}\r\n\
         Content-Type: application/offset+octet-stream\r\nContent-Length: {len}\r\n\r\n",
        port = node.port,
        len = chunk.len(),
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&chunk[..chunk.len() / 2]).await.unwrap();
    stream.flush().await.unwrap();
    let start = Instant::now();
    while node.upload_bytes().await <= before {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "node 1 never read the chunk"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    node.kill();
    drop(stream);
}

/// Appends the rest from `offset`, retrying while the killed node's lease still holds, and
/// returns the file the upload created.
async fn finish(client: &Client, upload: Uuid, size: u64, offset: u64, chunk: u64) -> Uuid {
    let mut offset = offset;
    let started = Instant::now();
    loop {
        let bytes = content(offset, chunk.min(size - offset));
        match client.append_chunk(upload, offset, bytes).await {
            Ok(ack) if ack.offset == size => return ack.file_id.expect("Rustdrive-File-Id"),
            Ok(ack) => offset = ack.offset,
            Err(e) if e.code() == Some(ErrorCode::Conflict) && started.elapsed() < LEASE_WAIT => {
                tokio::time::sleep(Duration::from_secs(2)).await;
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
